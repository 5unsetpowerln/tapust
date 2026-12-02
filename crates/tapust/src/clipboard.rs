//! The Wayland clipboard and primary selection, served on a thread of its
//! own with its own queue on the display connection winit opened (as
//! smithay-clipboard does), offering a copy as plain text and HTML, as
//! ghostty's copy_to_clipboard = mixed does.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel as std_channel};
use std::time::Duration;

use sctk::data_device_manager::data_device::{DataDevice, DataDeviceHandler};
use sctk::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use sctk::data_device_manager::data_source::{CopyPasteSource, DataSourceHandler};
use sctk::data_device_manager::{DataDeviceManagerState, WritePipe};
use sctk::primary_selection::PrimarySelectionManagerState;
use sctk::primary_selection::device::{PrimarySelectionDevice, PrimarySelectionDeviceHandler};
use sctk::primary_selection::selection::{PrimarySelectionSource, PrimarySelectionSourceHandler};
use sctk::reexports::calloop::channel::{self, Channel, Event as ChannelEvent};
use sctk::reexports::calloop::{EventLoop, LoopHandle, PostAction};
use sctk::reexports::calloop_wayland_source::WaylandSource;
use sctk::reexports::client::backend::{Backend, ObjectId};
use sctk::reexports::client::globals::registry_queue_init;
use sctk::reexports::client::protocol::wl_data_device::WlDataDevice;
use sctk::reexports::client::protocol::wl_data_device_manager::DndAction;
use sctk::reexports::client::protocol::wl_data_source::WlDataSource;
use sctk::reexports::client::protocol::wl_keyboard::{self, WlKeyboard};
use sctk::reexports::client::protocol::wl_pointer::WlPointer;
use sctk::reexports::client::protocol::wl_seat::WlSeat;
use sctk::reexports::client::protocol::wl_surface::WlSurface;
use sctk::reexports::client::{Connection, Dispatch, Proxy, QueueHandle};
use sctk::reexports::protocols::wp::primary_selection::zv1::client::zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1;
use sctk::reexports::protocols::wp::primary_selection::zv1::client::zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1;
use sctk::registry::{ProvidesRegistryState, RegistryState};
use sctk::seat::pointer::{PointerData, PointerEvent, PointerEventKind, PointerHandler};
use sctk::seat::{Capability, SeatHandler, SeatState};
use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};

/// Which selection: the clipboard, or the primary selection that selecting
/// text sets and the middle button pastes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    Clipboard,
    Primary,
}

/// The text types offered and taken, best first; `text/plain` without a
/// charset is taken only when no other is offered.
const TEXT: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
const HTML: &str = "text/html";

/// How long a paste waits for the selection's owner.
const LOAD_TIMEOUT: Duration = Duration::from_secs(5);

enum Request {
    Store { to: Selection, text: String, html: Option<String> },
    Load(Selection),
    Exit,
}

struct Clipboard {
    requests: channel::Sender<Request>,
    replies: Receiver<Option<String>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

thread_local! {
    /// The display's clipboard, once the first window is open.
    static CLIPBOARD: RefCell<Option<Clipboard>> = const { RefCell::new(None) };
}

/// Opens the clipboard of the display `window` is on, unless it is open;
/// there is none away from Wayland.
pub fn init(window: &impl HasDisplayHandle) {
    if CLIPBOARD.with_borrow(Option::is_some) {
        return;
    }
    let Ok(handle) = window.display_handle() else { return };
    let RawDisplayHandle::Wayland(display) = handle.as_raw() else { return };
    let display: *mut c_void = display.display.as_ptr();
    // SAFETY: winit's wl_display, which outlives the clipboard: `close`
    // ends the worker before the event loop ends.
    let backend = unsafe { Backend::from_foreign_display(display.cast()) };
    let connection = Connection::from_backend(backend);
    let (requests, channel) = channel::channel();
    let (reply, replies) = std_channel();
    let worker = std::thread::Builder::new().name("clipboard".into()).spawn(move || serve(connection, channel, reply)).ok();
    CLIPBOARD.with_borrow_mut(|c| *c = Some(Clipboard { requests, replies, worker }));
}

/// Closes the clipboard, before the display connection goes.
pub fn close() {
    if let Some(mut clipboard) = CLIPBOARD.with_borrow_mut(Option::take) {
        let _ = clipboard.requests.send(Request::Exit);
        if let Some(worker) = clipboard.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Puts `text` on `selection`, with `html`, the same text styled, as
/// text/html beside it.
pub fn store(to: Selection, text: &str, html: Option<&str>) {
    CLIPBOARD.with_borrow(|c| {
        if let Some(c) = c {
            let _ = c.requests.send(Request::Store { to, text: text.to_owned(), html: html.map(str::to_owned) });
        }
    });
}

/// The text on `selection`, waiting for its owner to send it; none when it
/// is empty or holds no text.
pub fn load(from: Selection) -> Option<String> {
    CLIPBOARD.with_borrow(|c| {
        let c = c.as_ref()?;
        c.requests.send(Request::Load(from)).ok()?;
        c.replies.recv_timeout(LOAD_TIMEOUT).ok().flatten()
    })
}

/// The worker: its own queue on the connection, the requests, and the pipes
/// of the transfers, on one calloop loop.
// An ObjectId keys the seats: its hash is its protocol id, which its inner
// state leaves alone.
#[allow(clippy::mutable_key_type)]
fn serve(connection: Connection, requests: Channel<Request>, reply: Sender<Option<String>>) {
    let Ok((globals, queue)) = registry_queue_init::<State>(&connection) else { return };
    let Ok(mut event_loop) = EventLoop::<State>::try_new() else { return };
    let qh = queue.handle();
    let data_manager = DataDeviceManagerState::bind(&globals, &qh).ok();
    let primary_manager = PrimarySelectionManagerState::bind(&globals, &qh).ok();
    let seat_state = SeatState::new(&globals, &qh);
    let seats = seat_state
        .seats()
        .map(|seat| (seat.id(), SeatInput::new(&seat, data_manager.as_ref(), primary_manager.as_ref(), &qh)))
        .collect();
    let mut state = State {
        registry: RegistryState::new(&globals),
        seat_state,
        seats,
        latest: None,
        data_manager,
        primary_manager,
        sources: Vec::new(),
        primary_sources: Vec::new(),
        contents: [Rc::default(), Rc::default()],
        loop_handle: event_loop.handle(),
        qh,
        reply,
        exit: false,
    };
    let inserted = event_loop.handle().insert_source(requests, |event, _, state: &mut State| {
        if let ChannelEvent::Msg(request) = event {
            match request {
                Request::Store { to, text, html } => state.store(to, text, html),
                Request::Load(from) => {
                    if !state.load(from) {
                        let _ = state.reply.send(None);
                    }
                }
                Request::Exit => state.exit = true,
            }
        }
    });
    if inserted.is_err() || WaylandSource::new(connection, queue).insert(event_loop.handle()).is_err() {
        return;
    }
    while !state.exit && event_loop.dispatch(None, &mut state).is_ok() {}
}

/// What a seat gives the clipboard: the devices, and the serial of its last
/// input, which a selection is set with.
#[derive(Default)]
struct SeatInput {
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    data_device: Option<DataDevice>,
    primary_device: Option<PrimarySelectionDevice>,
    focused: bool,
    serial: u32,
}

impl SeatInput {
    /// As GTK, a seat's selection devices come with the seat, also when it
    /// has no keyboard yet: a compositor (mutter) may not tell a device made
    /// after the keyboard's focus about the selection.
    fn new(
        seat: &WlSeat,
        data: Option<&DataDeviceManagerState>,
        primary: Option<&PrimarySelectionManagerState>,
        qh: &QueueHandle<State>,
    ) -> SeatInput {
        let mut input = SeatInput::default();
        input.data_device = data.map(|m| m.get_data_device(qh, seat));
        input.primary_device = primary.map(|m| m.get_selection_device(qh, seat));
        input
    }
}

impl Drop for SeatInput {
    fn drop(&mut self) {
        if let Some(keyboard) = self.keyboard.take().filter(|k| k.version() >= 3) {
            keyboard.release();
        }
        if let Some(pointer) = self.pointer.take().filter(|p| p.version() >= 3) {
            pointer.release();
        }
    }
}

/// What a selection offers: the text, and the HTML when there is one.
#[derive(Default)]
struct Contents {
    text: Vec<u8>,
    html: Option<Vec<u8>>,
}

struct State {
    registry: RegistryState,
    seat_state: SeatState,
    seats: HashMap<ObjectId, SeatInput>,
    /// The seat with the latest input.
    latest: Option<ObjectId>,
    data_manager: Option<DataDeviceManagerState>,
    primary_manager: Option<PrimarySelectionManagerState>,
    sources: Vec<CopyPasteSource>,
    primary_sources: Vec<PrimarySelectionSource>,
    /// The clipboard's and the primary selection's contents.
    contents: [Rc<Contents>; 2],
    loop_handle: LoopHandle<'static, State>,
    qh: QueueHandle<State>,
    reply: Sender<Option<String>>,
    exit: bool,
}

fn index(selection: Selection) -> usize {
    match selection {
        Selection::Clipboard => 0,
        Selection::Primary => 1,
    }
}

fn non_blocking(fd: &impl AsRawFd) -> bool {
    // SAFETY: plain fcntl calls on a descriptor the caller owns.
    unsafe {
        let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        flags >= 0 && libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
    }
}

/// The text type to take among those offered.
fn text_type(offered: &[String]) -> Option<String> {
    TEXT.iter().find(|t| offered.iter().any(|o| o == *t)).map(|t| (*t).to_owned())
}

impl State {
    /// The seat with the latest input, while the window has its keyboard.
    fn seat(&self) -> Option<&SeatInput> {
        self.seats.get(self.latest.as_ref()?).filter(|seat| seat.focused)
    }

    fn store(&mut self, to: Selection, text: String, html: Option<String>) {
        let html = html.map(String::into_bytes);
        let types: Vec<&str> = TEXT.iter().copied().chain(html.as_ref().map(|_| HTML)).collect();
        let Some(seat) = self.seat() else { return };
        let serial = seat.serial;
        match to {
            Selection::Clipboard => {
                let (Some(manager), Some(device)) = (&self.data_manager, &seat.data_device) else { return };
                let source = manager.create_copy_paste_source(&self.qh, types);
                source.set_selection(device, serial);
                self.sources.push(source);
            }
            Selection::Primary => {
                let (Some(manager), Some(device)) = (&self.primary_manager, &seat.primary_device) else { return };
                let source = manager.create_selection_source(&self.qh, types);
                source.set_selection(device, serial);
                self.primary_sources.push(source);
            }
        }
        self.contents[index(to)] = Rc::new(Contents { text: text.into_bytes(), html });
    }

    /// Asks the owner of `from` for its text, which the reply gets once
    /// read; false when there is none to ask for.
    fn load(&mut self, from: Selection) -> bool {
        let Some(seat) = self.seat() else { return false };
        let pipe = match from {
            Selection::Clipboard => {
                let Some(offer) = seat.data_device.as_ref().and_then(|d| d.data().selection_offer()) else { return false };
                let Some(mime) = offer.with_mime_types(text_type) else { return false };
                offer.receive(mime).ok()
            }
            Selection::Primary => {
                let Some(offer) = seat.primary_device.as_ref().and_then(|d| d.data().selection_offer()) else {
                    return false;
                };
                let Some(mime) = offer.with_mime_types(text_type) else { return false };
                offer.receive(mime).ok()
            }
        };
        let Some(pipe) = pipe.filter(non_blocking) else { return false };
        let mut read = Vec::new();
        let mut buffer = [0u8; 4096];
        self.loop_handle
            .insert_source(pipe, move |_, pipe, state| {
                // SAFETY: the pipe stays registered while it is read here.
                let file = unsafe { pipe.get_mut() };
                loop {
                    match file.read(&mut buffer) {
                        Ok(0) => {
                            // Text types end lines with CRLF; the terminal wants LF.
                            let text = String::from_utf8_lossy(&read).replace("\r\n", "\n");
                            let _ = state.reply.send(Some(text));
                            return PostAction::Remove;
                        }
                        Ok(n) => read.extend_from_slice(&buffer[..n]),
                        Err(err) if err.kind() == ErrorKind::WouldBlock => return PostAction::Continue,
                        Err(_) => {
                            let _ = state.reply.send(None);
                            return PostAction::Remove;
                        }
                    }
                }
            })
            .is_ok()
    }

    /// Writes `from`'s contents of `mime` to a reader's pipe.
    fn send(&mut self, from: Selection, mime: &str, pipe: WritePipe) {
        let contents = self.contents[index(from)].clone();
        let html = mime == HTML;
        if (!html && !TEXT.contains(&mime)) || (html && contents.html.is_none()) || !non_blocking(&pipe) {
            return;
        }
        let mut written = 0;
        let _ = self.loop_handle.insert_source(pipe, move |_, pipe, _| {
            let data = if html { contents.html.as_deref().unwrap_or_default() } else { &contents.text };
            // SAFETY: the pipe stays registered while it is written here.
            let file = unsafe { pipe.get_mut() };
            loop {
                match file.write(&data[written..]) {
                    Ok(n) => {
                        written += n;
                        if written == data.len() {
                            return PostAction::Remove;
                        }
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => return PostAction::Continue,
                    Err(_) => return PostAction::Remove,
                }
            }
        });
    }
}

impl SeatHandler for State {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: WlSeat) {
        let input = SeatInput::new(&seat, self.data_manager.as_ref(), self.primary_manager.as_ref(), qh);
        self.seats.insert(seat.id(), input);
    }

    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: WlSeat, capability: Capability) {
        let Some(input) = self.seats.get_mut(&seat.id()) else { return };
        match capability {
            // The keyboard's focus and serials set the selections.
            Capability::Keyboard => input.keyboard = Some(seat.get_keyboard(qh, seat.id())),
            Capability::Pointer => input.pointer = self.seat_state.get_pointer(qh, &seat).ok(),
            _ => {}
        }
    }

    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, seat: WlSeat, capability: Capability) {
        let Some(input) = self.seats.get_mut(&seat.id()) else { return };
        match capability {
            Capability::Keyboard => {
                input.focused = false;
                if let Some(keyboard) = input.keyboard.take().filter(|k| k.version() >= 3) {
                    keyboard.release();
                }
            }
            Capability::Pointer => {
                if let Some(pointer) = input.pointer.take().filter(|p| p.version() >= 3) {
                    pointer.release();
                }
            }
            _ => {}
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, seat: WlSeat) {
        self.seats.remove(&seat.id());
    }
}

impl PointerHandler for State {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, pointer: &WlPointer, events: &[PointerEvent]) {
        let Some(seat) = pointer.data::<PointerData>().map(|d| d.seat().id()) else { return };
        let Some(input) = self.seats.get_mut(&seat) else { return };
        for event in events {
            if let PointerEventKind::Press { serial, .. } | PointerEventKind::Release { serial, .. } = event.kind {
                input.serial = serial;
                self.latest = Some(seat.clone());
            }
        }
    }
}

impl Dispatch<WlKeyboard, ObjectId> for State {
    fn event(state: &mut State, _: &WlKeyboard, event: wl_keyboard::Event, seat: &ObjectId, _: &Connection, _: &QueueHandle<State>) {
        let Some(input) = state.seats.get_mut(seat) else { return };
        match event {
            wl_keyboard::Event::Key { serial, .. } | wl_keyboard::Event::Modifiers { serial, .. } => {
                input.serial = serial;
                state.latest = Some(seat.clone());
            }
            wl_keyboard::Event::Enter { serial, .. } => {
                input.serial = serial;
                input.focused = true;
                state.latest = Some(seat.clone());
            }
            wl_keyboard::Event::Leave { .. } => input.focused = false,
            _ => {}
        }
    }
}

impl DataDeviceHandler for State {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64, _: &WlSurface) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64) {}
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
}

impl DataOfferHandler for State {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}

impl DataSourceHandler for State {
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: Option<String>) {}

    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, mime: String, pipe: WritePipe) {
        self.send(Selection::Clipboard, &mime, pipe);
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        self.sources.retain(|s| s.inner() != source);
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

impl PrimarySelectionDeviceHandler for State {
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &ZwpPrimarySelectionDeviceV1) {}
}

impl PrimarySelectionSourceHandler for State {
    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &ZwpPrimarySelectionSourceV1, mime: String, pipe: WritePipe) {
        self.send(Selection::Primary, &mime, pipe);
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &ZwpPrimarySelectionSourceV1) {
        self.primary_sources.retain(|s| s.inner() != source);
    }
}

impl ProvidesRegistryState for State {
    sctk::registry_handlers![SeatState];

    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
}

sctk::delegate_seat!(State);
sctk::delegate_pointer!(State);
sctk::delegate_data_device!(State);
sctk::delegate_primary_selection!(State);
sctk::delegate_registry!(State);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_types_go_by_preference() {
        let offered = |types: &[&str]| types.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>();
        assert_eq!(text_type(&offered(&["text/plain", "UTF8_STRING"])).as_deref(), Some("UTF8_STRING"));
        assert_eq!(text_type(&offered(&["text/html", "text/plain;charset=utf-8"])).as_deref(), Some("text/plain;charset=utf-8"));
        assert_eq!(text_type(&offered(&["text/plain"])).as_deref(), Some("text/plain"));
        assert_eq!(text_type(&offered(&["image/png", "text/html"])), None);
    }
}
