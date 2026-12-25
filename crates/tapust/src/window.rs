//! A window showing one tmux session (ghostty's Window, window.blp and
//! split_tree.zig, with the interface drawn by tapust): every tmux window
//! of the session is a tab, every tab holds the split tree laid out in
//! the window's pixels. Tabs dragged between windows move their tmux
//! windows between the sessions.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mux::{
    Command, ConfirmTarget, Copied, CopyResult, Effect, InputKind, KeyResult, NewAt, Node, Overlay, PaneId, Rect, Session,
};
use render::frame::Frame;
use render::{Renderer, WindowSurface};
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{CursorIcon, Fullscreen, UserAttentionType, WindowAttributes, WindowId};

use crate::action::Action;
use crate::app::App;
use crate::bindings::{Binding, Press, Scroll, key_char};
use crate::clipboard::{self, Selection as Clip};
use crate::config::{Command as ConfigCommand, ConfirmClose, Decoration, NewTabPosition, ShowTabBar, Subtitle, TabBarPosition};
use crate::edit::{Edit, LineEdit};
use crate::input;
use crate::mainloop::{self, Source};
use crate::mouse;
use crate::palette::{self, Run};
use crate::profiles::Profile;
use crate::pty::{ChildExit, PaneIo, Program, Pty};
use crate::surface::{self, Button, Event, Surface};
use crate::theme;
use crate::ui::{self, ButtonLabel, Canvas, Colors, DialogView, Hit, MenuRow, Row, TabLabel, Tone};

/// How often foreground process names are checked (tmux `NAME_INTERVAL`).
const NAME_INTERVAL: Duration = Duration::from_millis(500);
/// A toast shows this long (libadwaita's default timeout).
const TOAST: Duration = Duration::from_secs(3);
/// How far a press moves before it drags.
const DRAG_START: f64 = 8.0;
/// How long a tab dropped outside its window waits for another tapust
/// window to say the pointer came to it.
pub const DROP_WAIT: Duration = Duration::from_millis(300);
/// A rectangle in device pixels: x, y, width, height.
type PixelRect = (i32, i32, u32, u32);

/// A terminal's size: columns, rows, and the cell in pixels.
type TermSize = (u16, u16, (u32, u32));

/// The pixels on each side of a divider that take the pointer (GTK's paned
/// handle's HANDLE_EXTRA_SIZE).
const DIVIDER_GRAB: i32 = 6;

mod tmux;

pub struct Pane {
    pub surface: Rc<Surface>,
    pub io: Option<PaneIo<term::Terminal>>,
    /// The directory the shell starts in.
    pub cwd: PathBuf,
    /// What the pane runs instead of the configured command: `-e`'s
    /// program, or its profile's.
    program: Option<Program>,
    /// The profile the pane started, which a split of it may start too.
    profile: Option<Profile>,
    /// The pane waits for its profile to be chosen, with the size it got
    /// meanwhile, if any.
    choosing: Option<Option<TermSize>>,
    /// The terminal title (OSC 0/2) last seen; empty until the program sets one.
    pub title: String,
    /// ghostty's surface title override (Change Terminal Title).
    pub title_override: Option<String>,
    /// The working directory the terminal reported (OSC 7), ghostty's pwd.
    pub pwd: Option<String>,
    /// ghostty's child_exited: the exit was handled and the pane stayed.
    child_exited: bool,
}

pub struct State {
    pub session: Session,
    pub panes: HashMap<PaneId, Pane>,
    /// The prompt or message on screen.
    shown: Option<Overlay>,
    window_title_override: Option<String>,
    tick: Option<Source>,
    /// The programs of the panes tmux runs in, by their pid, until the
    /// relay takes them.
    away: HashMap<u32, tmux::Away>,
    /// The programs that went on in tmux from here, by their pid.
    moved: tmux::Moves,
    /// The new tabs' panes that programs taken back start in.
    coming: HashMap<PaneId, tmux::Coming>,
}

/// The OS's window and what draws into it.
struct Os {
    window: Arc<winit::window::Window>,
    surface: WindowSurface,
    /// The interface over the panes, and the dialogs, lists and menus over it.
    ui: Renderer,
    modal: Renderer,
    cursor: Cell<CursorIcon>,
}

/// Where a split's divider is.
#[derive(Clone, Copy, Debug)]
struct Divider {
    /// The split's in-order index in the tree.
    index: usize,
    horizontal: bool,
    /// The divider's line.
    rect: (i32, i32, u32, u32),
    /// The split's start and length along its direction, and the limits of
    /// the divider's position there.
    start: i32,
    length: u32,
    min: u32,
    max: u32,
}

/// The window laid out: the tab bar, and the panes and dividers of the
/// current tab, in device pixels.
#[derive(Default)]
struct Geometry {
    size: (u32, u32),
    scale: f64,
    /// The tab bar's height, 0 when it is hidden, and its top.
    tab_bar: u32,
    tab_bar_y: i32,
    area: (i32, i32, u32, u32),
    panes: Vec<(PaneId, (i32, i32, u32, u32))>,
    dividers: Vec<Divider>,
    /// Each pane's splits from the outermost: index and direction.
    ancestors: HashMap<PaneId, Vec<(usize, bool)>>,
}

/// A divider on its way from `from` to the tree's ratio over
/// split-resize-transition (ghostty's animated resize).
#[derive(Clone, Copy, Debug)]
struct Transition {
    from: f64,
    start: Instant,
}

/// The ratios a tab's dividers show.
#[derive(Default)]
struct Ratios {
    /// The tree's ratios last seen, by in-order index, and its shape.
    target: Vec<f64>,
    shape: Vec<bool>,
    transitions: Vec<Option<Transition>>,
}

/// What a press that moves does.
enum Drag {
    /// A press on a tab, which becomes a drag once it moves: the tab's tmux
    /// window id, and whether it has left the tab bar.
    Tab { id: u32, from: (f64, f64), dragging: bool, out: bool },
    /// A divider being dragged.
    Divider(Divider),
    /// A pane carried by its drag handle.
    Pane { pane: PaneId, from: (f64, f64), dragging: bool },
    /// The scrollbar's thumb.
    Scrollbar { pane: PaneId, from_y: f64, from_top: f64 },
}

/// A dialog, list or menu over the window, which takes the keys.
enum Modal {
    Dialog(Dialog),
    List(List),
    Menu(Menu),
}

/// What a dialog asks about.
#[derive(Clone, Debug, PartialEq)]
enum Ask {
    /// tmux's confirm-before; its answer goes to the model.
    Confirm,
    /// tmux's prompt; its text goes to the model.
    Prompt,
    CloseSplit,
    CloseTab(u32),
    CloseWindow,
    Quit,
    Title(TitleTarget),
    ConfigErrors,
    Paste(String),
    About,
}

struct Dialog {
    ask: Ask,
    heading: String,
    body: String,
    text: Option<(String, usize)>,
    entry: Option<LineEdit>,
    buttons: Vec<ButtonLabel>,
    /// What each button answers.
    responses: Vec<&'static str>,
    focus: usize,
    /// The response for Escape.
    cancel: &'static str,
    /// tmux's incremental search: the pane's last search for C-s and C-r
    /// in an empty prompt.
    incremental: Option<String>,
    /// How far the text box scrolls, as the last frame wrapped it.
    text_max: usize,
}

/// What a list chooses from.
enum ListKind {
    /// The command palette, run on the pane it was opened for.
    Palette(PaneId),
    TabOverview,
    /// The profiles for a new pane, which closes if none is chosen.
    Profiles(PaneId),
}

/// What a list shows: its entries, the one selected first, the one in
/// bold (the default profile), and the profiles its entries start, by
/// index.
struct Choices {
    entries: Vec<palette::Entry>,
    selected: usize,
    bold: Option<usize>,
    profiles: Vec<Profile>,
}

struct List {
    kind: ListKind,
    entries: Vec<palette::Entry>,
    /// The profiles the entries start, by index.
    profiles: Vec<Profile>,
    query: LineEdit,
    shown: Vec<usize>,
    selected: usize,
    scroll: usize,
    /// The rows the last frame had room for.
    fit: usize,
    /// The entry shown in bold: the default profile.
    bold: Option<usize>,
}

struct Menu {
    at: (f64, f64),
    items: Vec<(MenuRow, Action)>,
    selected: Option<usize>,
    /// The tab a tab's menu is for.
    tab: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TitleTarget {
    /// The tab of the window with this tmux id.
    Tab(u32),
    Window,
    Surface,
}

/// The frames a window drew, for tests: how many, and the bright pixels
/// in each pane's rectangle of the last one, where frames can be read back.
#[cfg(test)]
#[derive(Default)]
struct Shown {
    frames: u32,
    bright: HashMap<PaneId, usize>,
}

/// The key held down, a press of which again is a repeat: winit marks the
/// repeats it makes, but a compositor or an input method that repeats keys
/// itself sends presses again without a release. The GTK version took any
/// such press as a repeat (GTK marks none), so that a `-r` binding goes on
/// past the repeat time for as long as its key is held.
#[derive(Default)]
struct HeldKey(Cell<Option<PhysicalKey>>);

impl HeldKey {
    /// A press of `key`, `marked` a repeat by winit: whether it repeats.
    fn pressed(&self, key: PhysicalKey, marked: bool) -> bool {
        let held = self.0.replace(Some(key)) == Some(key);
        held || marked
    }

    fn released(&self, key: PhysicalKey) {
        if self.0.get() == Some(key) {
            self.0.set(None);
        }
    }

    /// The window lost the keyboard: a key released then ends its repeats too.
    fn clear(&self) {
        self.0.set(None);
    }
}

/// A tab dropped outside its window, which another window may take.
pub struct TabDrop {
    pub from: Weak<Window>,
    pub id: u32,
    pub until: Instant,
}

/// A window (ghostty's Window) showing one tmux session; it is the
/// session's client.
pub struct Window {
    app: Rc<App>,
    pub state: RefCell<State>,
    os: RefCell<Option<Os>>,
    modal: RefCell<Option<Modal>>,
    toasts: RefCell<Vec<(String, Instant)>>,
    /// Tabs whose bell rang while another was selected.
    attention: RefCell<HashSet<u32>>,
    geometry: RefCell<Geometry>,
    ratios: RefCell<HashMap<u32, Ratios>>,
    /// The last frame's interface and its open box, which clicks hit.
    ui: RefCell<Canvas>,
    modal_ui: RefCell<Option<Canvas>>,
    mods: Cell<ModifiersState>,
    pointer: Cell<Option<(f64, f64)>>,
    drag: RefCell<Option<Drag>>,
    /// The pane a button went down in, which gets the pointer until it
    /// goes up (GTK's implicit grab).
    grab: Cell<Option<PaneId>>,
    /// The pane whose scrollbar the pointer is over.
    scrollbar_over: Cell<Option<PaneId>>,
    /// The input method is on: it takes the keys meant as text.
    ime_on: Cell<bool>,
    /// The profile that the next new pane starts, chosen in the palette.
    next_profile: RefCell<Option<Profile>>,
    /// The input method's cursor area last given: giving it commits the
    /// text input's state, which mutter answers with the preedit again, so
    /// an unchanged one is not given again (as GTK).
    ime_area: Cell<Option<(i32, i32, u32, u32)>>,
    /// The tab bar's first shown tab, and the selected tab it last scrolled
    /// into view.
    tab_scroll: Cell<(usize, Option<u32>)>,
    /// The index and x range of each tab the bar shows.
    tab_ranges: RefCell<Vec<(usize, (i32, i32))>>,
    /// The window has the keyboard focus.
    active: Cell<bool>,
    held_key: HeldKey,
    reconcile_pending: Cell<bool>,
    /// The window's minimum size, in logical pixels, from the first
    /// surface's cell.
    min_size: Cell<Option<(u32, u32)>>,
    /// The size to open the OS window with, in device pixels.
    initial_size: Cell<Option<(u32, u32)>>,
    /// The session ended while the tab overview was open: the window
    /// stays (ghostty's tabViewNPages) and the next new tab starts a session.
    session_ended: Cell<bool>,
    /// The window is going away.
    closing: Cell<bool>,
    /// The interface changed and the window draws again.
    dirty: Cell<bool>,
    /// The active pane has a selection (ghostty's Copy action is enabled).
    copy_enabled: Cell<bool>,
    timers: RefCell<Vec<Source>>,
    #[cfg(test)]
    shown: RefCell<Shown>,
}

/// ghostty's CloseConfirmationDialog.
fn close_dialog(ask: Ask, heading: &str, body: &str) -> Dialog {
    Dialog {
        ask,
        heading: heading.to_owned(),
        body: body.to_owned(),
        text: None,
        entry: None,
        buttons: vec![
            ButtonLabel { label: "Cancel".to_owned(), tone: Tone::Plain },
            ButtonLabel { label: "Close".to_owned(), tone: Tone::Destructive },
        ],
        responses: vec!["cancel", "close"],
        focus: 0,
        cancel: "cancel",
        incremental: None,
        text_max: 0,
    }
}

/// A dialog with an entry: ghostty's TitleDialog, and tmux's prompts.
fn prompt_dialog(ask: Ask, heading: &str, body: &str, text: &str) -> Dialog {
    let mut entry = LineEdit::new(text);
    entry.select_all();
    Dialog {
        ask,
        heading: heading.to_owned(),
        body: body.to_owned(),
        text: None,
        entry: Some(entry),
        buttons: vec![
            ButtonLabel { label: "Cancel".to_owned(), tone: Tone::Plain },
            ButtonLabel { label: "OK".to_owned(), tone: Tone::Suggested },
        ],
        responses: vec!["cancel", "ok"],
        focus: 1,
        cancel: "cancel",
        incremental: None,
        text_max: 0,
    }
}

/// The OS window's attributes for `config`.
fn attributes(title: &str, size: Option<(u32, u32)>, decorated: bool) -> WindowAttributes {
    let mut attributes = WindowAttributes::default().with_title(title).with_decorations(decorated).with_transparent(true);
    attributes = match size {
        Some((w, h)) => attributes.with_inner_size(PhysicalSize::new(w, h)),
        None => attributes.with_inner_size(LogicalSize::new(800, 600)),
    };
    #[cfg(target_os = "linux")]
    {
        use winit::platform::wayland::WindowAttributesExtWayland;
        attributes = attributes.with_name(theme::APP_ID, "tapust");
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXICON, SM_CXSMICON};
        use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
        use winit::window::Icon;
        // tapust.exe's icon (build.rs), at the sizes of the title bar and
        // of the taskbar and Alt+Tab.
        let icon = |metric| {
            // SAFETY: GetSystemMetrics only reads a system setting.
            let side = unsafe { GetSystemMetrics(metric) }.max(16) as u32;
            Icon::from_resource(1, Some(PhysicalSize::new(side, side))).ok()
        };
        attributes = attributes.with_window_icon(icon(SM_CXSMICON)).with_taskbar_icon(icon(SM_CXICON));
    }
    attributes
}

/// The ratios of the tree's splits in order, and whether each is side by side.
fn tree_ratios(node: &Node, ratios: &mut Vec<f64>, shape: &mut Vec<bool>) {
    if let Node::Split(s) = node {
        tree_ratios(&s.first, ratios, shape);
        ratios.push(s.ratio);
        shape.push(s.horizontal);
        tree_ratios(&s.second, ratios, shape);
    }
}

/// The smallest size of the tree in device pixels: its panes' smallest
/// sizes and the dividers between them.
fn min_size(node: &Node, pane_min: &dyn Fn(PaneId) -> (u32, u32)) -> (u32, u32) {
    match node {
        Node::Leaf(pane) => pane_min(*pane),
        Node::Split(s) => {
            let (a, b) = (min_size(&s.first, pane_min), min_size(&s.second, pane_min));
            if s.horizontal { (a.0 + 1 + b.0, a.1.max(b.1)) } else { (a.0.max(b.0), a.1 + 1 + b.1) }
        }
    }
}

/// Lays `node` out in `rect`: each split gives its first child the share
/// of its ratio of the length without the one-pixel divider, within the
/// children's smallest sizes (GtkPaned without shrinking).
fn place(
    node: &Node,
    rect: (i32, i32, u32, u32),
    ratios: &[f64],
    counter: &mut usize,
    path: &mut Vec<(usize, bool)>,
    pane_min: &dyn Fn(PaneId) -> (u32, u32),
    out: &mut Geometry,
) {
    let s = match node {
        Node::Leaf(pane) => {
            out.panes.push((*pane, rect));
            out.ancestors.insert(*pane, path.clone());
            return;
        }
        Node::Split(s) => s,
    };
    let (x, y, w, h) = rect;
    let (start, length) = if s.horizontal { (x, w) } else { (y, h) };
    let (min_a, min_b) = (min_size(&s.first, pane_min), min_size(&s.second, pane_min));
    let (min_a, min_b) = if s.horizontal { (min_a.0, min_b.0) } else { (min_a.1, min_b.1) };
    let space = length.saturating_sub(1);
    let max = space.saturating_sub(min_b).max(min_a.min(space));
    // The first child's in-order splits come before this one's index.
    let index = *counter + s.first.split_count();
    let ratio = ratios.get(index).copied().unwrap_or(s.ratio);
    let pos = ((f64::from(space) * ratio).round() as u32).clamp(min_a.min(max), max);
    let (first, line, second) = if s.horizontal {
        ((x, y, pos, h), (x + pos as i32, y, 1, h), (x + pos as i32 + 1, y, space - pos, h))
    } else {
        ((x, y, w, pos), (x, y + pos as i32, w, 1), (x, y + pos as i32 + 1, w, space - pos))
    };
    path.push((index, s.horizontal));
    place(&s.first, first, ratios, counter, path, pane_min, out);
    *counter += 1;
    out.dividers.push(Divider { index, horizontal: s.horizontal, rect: line, start, length, min: min_a.min(max), max });
    place(&s.second, second, ratios, counter, path, pane_min, out);
    path.pop();
}

/// ghostty's ease-out over split-resize-transition.
fn eased(t: Transition, duration: Duration, to: f64) -> (f64, bool) {
    let done = (t.start.elapsed().as_secs_f64() / duration.as_secs_f64().max(1e-6)).clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - done).powi(3);
    (t.from + (to - t.from) * eased, done >= 1.0)
}

fn mouse_mods(mods: ModifiersState) -> mouse::Mods {
    mouse::Mods { shift: mods.shift_key(), alt: mods.alt_key(), ctrl: mods.control_key() }
}

fn cursor_icon(name: &str) -> CursorIcon {
    name.parse().unwrap_or(CursorIcon::Default)
}

fn inside((x, y, w, h): (i32, i32, u32, u32), (px, py): (f64, f64)) -> bool {
    px >= f64::from(x) && py >= f64::from(y) && px < f64::from(x) + f64::from(w) && py < f64::from(y) + f64::from(h)
}

impl Window {
    pub fn build(app: &Rc<App>, session: Session) -> Rc<Window> {
        let win = Rc::new(Window {
            app: app.clone(),
            state: RefCell::new(State {
                session,
                panes: HashMap::new(),
                shown: None,
                window_title_override: None,
                tick: None,
                away: HashMap::new(),
                moved: HashMap::new(),
                coming: HashMap::new(),
            }),
            os: RefCell::new(None),
            modal: RefCell::new(None),
            toasts: RefCell::new(Vec::new()),
            attention: RefCell::new(HashSet::new()),
            geometry: RefCell::new(Geometry { scale: app.first_scale(), ..Geometry::default() }),
            ratios: RefCell::new(HashMap::new()),
            ui: RefCell::new(Canvas::new((1, 1))),
            modal_ui: RefCell::new(None),
            mods: Cell::new(ModifiersState::empty()),
            pointer: Cell::new(None),
            drag: RefCell::new(None),
            grab: Cell::new(None),
            scrollbar_over: Cell::new(None),
            ime_on: Cell::new(true),
            next_profile: RefCell::new(None),
            ime_area: Cell::new(None),
            tab_scroll: Cell::new((0, None)),
            tab_ranges: RefCell::new(Vec::new()),
            active: Cell::new(false),
            held_key: HeldKey::default(),
            reconcile_pending: Cell::new(false),
            min_size: Cell::new(None),
            initial_size: Cell::new(None),
            session_ended: Cell::new(false),
            closing: Cell::new(false),
            dirty: Cell::new(true),
            copy_enabled: Cell::new(false),
            timers: RefCell::new(Vec::new()),
            #[cfg(test)]
            shown: RefCell::new(Shown::default()),
        });
        win.start_timers();
        win
    }

    pub fn id(&self) -> Option<WindowId> {
        self.os.borrow().as_ref().map(|os| os.window.id())
    }

    pub fn is_open(&self) -> bool {
        self.os.borrow().is_some()
    }

    pub fn is_active(&self) -> bool {
        self.active.get()
    }

    pub fn is_closing(&self) -> bool {
        self.closing.get()
    }

    /// Opens the OS window, with the size the first pane estimated.
    pub fn open(self: &Rc<Self>, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let config = self.app.config();
        let title = self.title_text();
        let decorated = config.window_decoration != Decoration::None;
        let attributes = attributes(&title, self.initial_size.get(), decorated);
        let window = Arc::new(event_loop.create_window(attributes).map_err(|err| format!("cannot open a window: {err}"))?);
        window.set_ime_allowed(true);
        clipboard::init(&*window);
        let gpu = self.app.gpu()?;
        let size = window.inner_size();
        let mut surface = WindowSurface::new(&gpu, window.clone())?;
        surface.resize(&gpu, size.width.max(1), size.height.max(1));
        let format = surface.format();
        let fonts = self.app.ui_fonts(window.scale_factor()).ok_or("cannot load the interface's fonts")?;
        let ui = Renderer::new(&gpu, format, fonts.clone());
        let modal = Renderer::new(&gpu, format, fonts);
        *self.os.borrow_mut() = Some(Os { window, surface, ui, modal, cursor: Cell::new(CursorIcon::Default) });
        self.apply_min_size();
        self.relayout();
        Ok(())
    }

    /// Gives the OS window its minimum size, once the first surface's cell
    /// is known; the cell may come before the window opens.
    fn apply_min_size(&self) {
        if let (Some((width, height)), Some(window)) = (self.min_size.get(), self.window()) {
            window.set_min_inner_size(Some(LogicalSize::new(width, height)));
        }
    }

    /// The configuration changed: the interface's fonts and the decorations
    /// follow it.
    pub fn reload_interface(self: &Rc<Self>) {
        let config = self.app.config();
        if let Some(os) = self.os.borrow_mut().as_mut() {
            if let Some(fonts) = self.app.ui_fonts(os.window.scale_factor()) {
                os.ui.set_fonts(fonts.clone());
                os.modal.set_fonts(fonts);
            }
            os.window.set_decorations(config.window_decoration != Decoration::None);
        }
        self.dirty.set(true);
    }

    fn window(&self) -> Option<Arc<winit::window::Window>> {
        self.os.borrow().as_ref().map(|os| os.window.clone())
    }

    fn start_timers(self: &Rc<Self>) {
        // ghostty's termios timer: polls each PTY for a password prompt.
        let weak = Rc::downgrade(self);
        let termios = mainloop::timeout(theme::TERMIOS_POLL, move || {
            let Some(win) = weak.upgrade() else { return false };
            for p in win.state.borrow().panes.values() {
                if let Some(io) = &p.io {
                    p.surface.set_password_input(io.shared.password_input());
                }
            }
            true
        });
        let weak = Rc::downgrade(self);
        let names = mainloop::timeout(NAME_INTERVAL, move || {
            let Some(win) = weak.upgrade() else { return false };
            win.update_names();
            true
        });
        self.timers.borrow_mut().extend([termios, names]);
    }

    /// ghostty's new tab, at window-new-tab-position.
    fn new_tab(self: &Rc<Self>) {
        self.command(Command::NewWindow { cwd_of_active: true, at: self.new_tab_at() });
    }

    /// Where a new tab goes: window-new-tab-position.
    fn new_tab_at(&self) -> NewAt {
        match self.app.config().window_new_tab_position {
            NewTabPosition::Current => NewAt::AfterCurrent,
            NewTabPosition::End => NewAt::AfterLast,
        }
    }

    /// Carries out a menu's or the palette's action.
    fn run_action(self: &Rc<Self>, action: Action) {
        let split = |horizontal, before| Command::SplitWindow { horizontal, before, full: false, cwd_of_active: true };
        match action {
            Action::Copy => {
                if let Some(surface) = self.active_surface() {
                    self.copy(&surface);
                }
            }
            Action::Paste => self.paste(Clip::Clipboard),
            Action::NotifyOnNextCommandFinish => {
                if let Some(surface) = self.active_surface() {
                    surface.toggle_notify_next_command();
                }
            }
            Action::Clear => self.clear(),
            Action::Reset => self.reset(),
            Action::PromptSurfaceTitle => self.title_dialog(TitleTarget::Surface),
            Action::PromptTabTitle => self.title_dialog(TitleTarget::Tab(self.current_window_id())),
            Action::PromptWindowTitle => self.title_dialog(TitleTarget::Window),
            Action::SplitUp => self.command(split(false, true)),
            Action::SplitDown => self.command(split(false, false)),
            Action::SplitLeft => self.command(split(true, true)),
            Action::SplitRight => self.command(split(true, false)),
            Action::CloseSplit => self.confirm_close_split(),
            Action::NewTab => self.new_tab(),
            Action::CloseTab => {
                let id = self.current_window_id();
                self.close_tab(id);
            }
            Action::NewWindow => {
                let parent = self.state.borrow().session.active_pane();
                self.app.new_window(Some(parent));
            }
            Action::CloseWindow => self.close_request(),
            Action::ToggleFullscreen => {
                if let Some(window) = self.window() {
                    let full = window.fullscreen().is_some();
                    window.set_fullscreen((!full).then_some(Fullscreen::Borderless(None)));
                }
            }
            Action::ToggleTabOverview => self.toggle_overview(),
            Action::OpenConfig { new_window } => self.app.open_config(new_window),
            Action::ReloadConfig => self.app.reload_config(),
            Action::About => {
                let mut about = close_dialog(Ask::About, "tapust", &format!("Version {}", env!("CARGO_PKG_VERSION")));
                about.buttons = vec![ButtonLabel { label: "Close".to_owned(), tone: Tone::Plain }];
                about.responses = vec!["close"];
                about.cancel = "close";
                self.show_modal(Modal::Dialog(about));
            }
            Action::Quit => self.app.quit(),
        }
    }

    /// Runs a tmux command on the current window.
    fn command(self: &Rc<Self>, cmd: Command) {
        let out = self.state.borrow_mut().session.command(&cmd);
        if let Some(error) = out.error {
            self.toast(&error);
        }
        self.apply(out.effects);
        self.queue_reconcile();
    }

    fn current_window_id(&self) -> u32 {
        self.state.borrow().session.windows().into_iter().find(|w| w.active).expect("the current window").id
    }

    /// ghostty's ringBell with the default bell-features (attention, title):
    /// the tab of an unselected window needs attention, a window that is not
    /// active asks the compositor for attention, and the surface rings unless
    /// it has focus.
    fn ring_bell(self: &Rc<Self>, pane: PaneId, surface: &Surface) {
        let tab = {
            let st = self.state.borrow();
            st.session.windows().into_iter().find(|w| w.panes.iter().any(|p| p.pane == pane)).filter(|w| !w.active).map(|w| w.id)
        };
        if let Some(id) = tab {
            self.attention.borrow_mut().insert(id);
            self.dirty.set(true);
        }
        if !self.active.get()
            && let Some(window) = self.window()
        {
            window.request_user_attention(Some(UserAttentionType::Informational));
        }
        surface.set_bell_ringing(true);
    }

    pub fn handle(self: &Rc<Self>, event: Event) -> bool {
        match event {
            Event::Resized { pane, cols, rows, cell } => {
                self.resized(pane, cols, rows, cell);
                true
            }
            Event::PastePrimary => {
                self.paste(Clip::Primary);
                true
            }
            Event::SwipeTab { next } => {
                self.select_tab(next);
                true
            }
            Event::ContextMenu { pane, x, y } => {
                let rect = self.state.borrow().panes.get(&pane).map(|p| p.surface.rect());
                if let Some((px, py, _, _)) = rect {
                    self.context_menu((f64::from(px) + x, f64::from(py) + y));
                }
                true
            }
            Event::SelectionChanged => {
                self.sync_copy_action();
                true
            }
            Event::SelectionCopied => {
                self.toast("Copied to clipboard");
                true
            }
            Event::BellChanged => {
                self.queue_reconcile();
                true
            }
            Event::CellSize { cell: (cw, ch), scale, padding } => {
                // ghostty's size_limit at the first surface's init: ten
                // columns and four rows of device pixels, used as logical.
                if self.min_size.get().is_none() {
                    self.min_size.set(Some((cw * 10, ch * 4)));
                    self.apply_min_size();
                    if self.window().is_some() {
                        self.initial_size((cw, ch), scale, padding);
                    }
                }
                true
            }
            Event::Focused { pane } => {
                let Ok(mut st) = self.state.try_borrow_mut() else { return true };
                if st.session.active_pane() != pane {
                    let effects = st.session.focus_pane(pane);
                    drop(st);
                    self.apply(effects);
                    self.queue_reconcile();
                }
                true
            }
            Event::ChildExitedClose { pane } => {
                self.close_pane(pane);
                true
            }
            Event::CopyWheel { pane, up, lines } => {
                let effects = self.state.borrow_mut().session.wheel(pane, up, lines);
                self.apply(effects);
                self.queue_reconcile();
                true
            }
        }
    }

    /// A key press on `pane`; `commit` is text the layout composed for it
    /// (a dead key), typed as it is.
    fn key(self: &Rc<Self>, pane: PaneId, press: Press, commit: Option<String>, repeat: bool) -> bool {
        // ghostty's bindings come before the tmux key tables. A performable
        // one that could not be performed is no binding, and an unconsumed
        // one lets the key go on too.
        let bound = self.app.config().keybind.lookup(&press);
        if let Some(bound) = bound {
            let performed = self.perform(pane, bound.binding);
            if bound.consumed && (performed || !bound.performable) {
                return true;
            }
        }
        let (key, text) = match commit {
            Some(text) => {
                self.type_text(pane, &text, repeat);
                return true;
            }
            None => match input::from_press(&press) {
                Some(key) => key,
                None => return false,
            },
        };
        self.send_key(pane, key, text, repeat);
        true
    }

    /// Text typed as it is, character by character.
    fn type_text(self: &Rc<Self>, pane: PaneId, text: &str, repeat: bool) {
        for c in text.chars().filter(|c| !c.is_control()) {
            let key = mux::Key { code: mux::KeyCode::Char(c), mods: mux::Mods::default() };
            self.send_key(pane, key, Some(c.to_string()), repeat);
        }
    }

    /// Carries out a binding on the pane; returns whether it could
    /// (ghostty's performable: a copy needs a selection).
    fn perform(self: &Rc<Self>, pane: PaneId, binding: Binding) -> bool {
        let Some(surface) = self.state.borrow().panes.get(&pane).map(|p| p.surface.clone()) else { return false };
        match binding {
            Binding::StartSearch => surface.start_search(),
            Binding::Copy => return self.copy(&surface),
            Binding::Paste { primary } => self.paste(if primary { Clip::Primary } else { Clip::Clipboard }),
            Binding::Scroll(scroll) => surface.scroll(scroll),
            Binding::SelectAll => surface.select_all(),
            Binding::FontSize(change) => surface.change_font_size(change),
            Binding::ToggleCommandPalette => self.open_palette(pane),
            Binding::OpenConfig { new_window } => self.app.open_config(new_window),
            Binding::ReloadConfig => self.app.reload_config(),
            Binding::NewWindow => self.run_action(Action::NewWindow),
            Binding::Tab { next } => return self.select_tab(next),
        }
        self.dirty.set(true);
        true
    }

    /// ghostty's selectTab for previous_tab and next_tab: the tab before or
    /// after the selected one, wrapping around; false when there is no
    /// other tab.
    fn select_tab(self: &Rc<Self>, next: bool) -> bool {
        let windows = self.state.borrow().session.windows();
        let Some(current) = windows.iter().position(|w| w.active) else { return false };
        let total = windows.len();
        let goto = if next { (current + 1) % total } else { (current + total - 1) % total };
        if goto == current {
            return false;
        }
        self.command(Command::SelectWindow(windows[goto].index));
        true
    }

    /// ghostty's toggleCommandPalette: ctrl+shift+p in the palette closes
    /// it. Its entries run on `pane`, where it was opened.
    fn open_palette(self: &Rc<Self>, pane: PaneId) {
        let kind = ListKind::Palette(pane);
        let Some(choices) = self.choices(&kind) else { return };
        self.show_list(kind, choices);
        crate::profiles::refresh(&self.app.config(), crate::app::profiles_found);
    }

    /// What a list of `kind` that profiles are part of shows: the profile
    /// list's profiles, those chosen most and lately first, with the
    /// default in bold; or the command palette's commands, profiles and
    /// terminals.
    fn choices(&self, kind: &ListKind) -> Option<Choices> {
        let config = self.app.config();
        let (profiles, default) = crate::profiles::profiles(&config);
        match kind {
            ListKind::Profiles(_) => {
                let (profiles, default, selected) = crate::profiles::by_use(profiles, default);
                Some(Choices { entries: palette::profile_choices(&profiles), selected, bold: Some(default), profiles })
            }
            ListKind::Palette(_) => {
                let mut entries = palette::commands(&config, self.app.prefix());
                entries.extend(palette::profile_commands(&profiles));
                entries.extend(self.app.focus_entries());
                entries.sort_by(palette::compare);
                Some(Choices { entries, selected: 0, bold: None, profiles })
            }
            ListKind::TabOverview => None,
        }
    }

    /// The system's profiles were found again and changed: an open profile
    /// list or command palette shows them, keeping what was typed and the
    /// selected row.
    pub fn profiles_found(self: &Rc<Self>) {
        let mut modal = self.modal.borrow_mut();
        let Some(Modal::List(list)) = modal.as_mut() else { return };
        let Some(choices) = self.choices(&list.kind) else { return };
        let selected = list.shown.get(list.selected).map(|&i| list.entries[i].title.clone());
        list.entries = choices.entries;
        list.profiles = choices.profiles;
        list.bold = choices.bold;
        list.shown = palette::filter(&list.entries, list.query.text());
        let first = list.shown.iter().position(|&i| i == choices.selected).unwrap_or(0);
        let kept = selected.and_then(|title| list.shown.iter().position(|&i| list.entries[i].title == title));
        list.selected = kept.unwrap_or(first);
        drop(modal);
        self.dirty.set(true);
    }

    /// libadwaita's tab overview, as a list of the tabs to choose from.
    fn toggle_overview(self: &Rc<Self>) {
        if matches!(&*self.modal.borrow(), Some(Modal::List(List { kind: ListKind::TabOverview, .. }))) {
            self.close_modal();
            return;
        }
        let windows = self.state.borrow().session.windows();
        let mut entries: Vec<palette::Entry> = windows
            .iter()
            .map(|info| palette::Entry {
                title: self.tab_title(info),
                description: String::new(),
                action: self.tab_pwd(info).unwrap_or_default(),
                accel: String::new(),
                run: Run::Tab(info.id),
                order: u64::from(info.index),
            })
            .collect();
        let selected = windows.iter().position(|w| w.active).unwrap_or(0);
        entries.push(palette::Entry {
            title: "New Tab".to_owned(),
            description: String::new(),
            action: String::new(),
            accel: String::new(),
            run: Run::Action(Action::NewTab),
            order: u64::MAX,
        });
        self.show_list(ListKind::TabOverview, Choices { entries, selected, bold: None, profiles: Vec::new() });
    }

    /// The profile list for `pane`, which starts the one chosen: those
    /// chosen most and lately first and selected, the default in bold. It
    /// opens with the profiles last found and shows those found again as
    /// soon as they are.
    fn choose_profile(self: &Rc<Self>, pane: PaneId) {
        let kind = ListKind::Profiles(pane);
        let Some(choices) = self.choices(&kind) else { return };
        self.show_list(kind, choices);
        crate::profiles::refresh(&self.app.config(), crate::app::profiles_found);
    }

    /// Starts `profile` in the waiting `pane`, at once if it has its size.
    fn start_profile(self: &Rc<Self>, pane: PaneId, profile: Profile) {
        {
            let mut st = self.state.borrow_mut();
            let st = &mut *st;
            let Some(p) = st.panes.get_mut(&pane) else { return };
            p.program = Some(profile.program_in(p.pwd.as_deref()));
            p.profile = Some(profile);
            if let Some(Some((cols, rows, cell))) = p.choosing.take() {
                self.spawn(st, pane, cols, rows, cell);
            }
        }
        self.queue_reconcile();
    }

    /// Shows a list of `choices`.
    fn show_list(self: &Rc<Self>, kind: ListKind, choices: Choices) {
        let Choices { entries, selected, bold, profiles } = choices;
        let shown = palette::filter(&entries, "");
        let list = List { kind, entries, profiles, query: LineEdit::default(), shown, selected, scroll: 0, fit: 1, bold };
        self.show_modal(Modal::List(list));
    }

    /// Runs a command palette entry as its key binding or menu item does,
    /// with the profile it names, if any; nothing runs on a pane that went
    /// away while the palette was open.
    fn run_entry(self: &Rc<Self>, pane: Option<PaneId>, run: Run, profile: Option<Profile>) {
        let pane = pane.unwrap_or_else(|| self.state.borrow().session.active_pane());
        if !self.state.borrow().panes.contains_key(&pane) && !matches!(run, Run::Tab(_)) {
            return;
        }
        match run {
            Run::Binding(binding) => {
                self.perform(pane, binding);
            }
            Run::Prefix(key) => {
                let effects = self.state.borrow_mut().session.run_prefix_binding(key, Instant::now());
                self.apply(effects);
                self.queue_reconcile();
                self.schedule_tick();
            }
            Run::Profile { key, .. } => {
                *self.next_profile.borrow_mut() = profile;
                let effects = self.state.borrow_mut().session.run_prefix_binding(key, Instant::now());
                self.apply(effects);
                self.next_profile.borrow_mut().take();
                self.queue_reconcile();
                self.schedule_tick();
            }
            Run::ChooseProfile(_) => {
                if let Some(profile) = profile {
                    self.start_profile(pane, profile);
                }
            }
            Run::Action(action) => self.run_action(action),
            Run::Focus(id) => self.app.present_surface(id),
            Run::Tab(id) => {
                let index = self.state.borrow().session.windows().into_iter().find(|w| w.id == id).map(|w| w.index);
                if let Some(index) = index {
                    self.command(Command::SelectWindow(index));
                }
            }
        }
    }

    /// `repeat` is an automatic repeat of a key held down.
    fn send_key(self: &Rc<Self>, pane: PaneId, key: mux::Key, text: Option<String>, repeat: bool) {
        // Any key the terminal uses stops the bell (ghostty's keyEvent).
        let surface = self.state.borrow().panes.get(&pane).map(|p| p.surface.clone());
        if let Some(surface) = surface {
            surface.set_bell_ringing(false);
        }
        let mut st = self.state.borrow_mut();
        let result = if repeat { st.session.key_repeat(key, Instant::now()) } else { st.session.key(key, Instant::now()) };
        match result {
            KeyResult::Forward(id) => {
                let target = if st.panes.contains_key(&id) { id } else { pane };
                let mut typed = None;
                let mut close = false;
                if let Some(p) = st.panes.get(&target)
                    && let Some(io) = &p.io
                {
                    let app_cursor = io.shared.term.lock().modes().app_cursor;
                    let mut bytes = Vec::new();
                    input::encode(key, text.as_deref(), app_cursor, &mut bytes);
                    // ghostty's keyCallback: a key that encodes to something
                    // closes a surface whose child exited.
                    if p.child_exited && !bytes.is_empty() {
                        close = true;
                    } else {
                        io.shared.write(&bytes);
                        if !bytes.is_empty() {
                            typed = Some(p.surface.clone());
                        }
                    }
                }
                drop(st);
                if close {
                    self.close_pane(target);
                }
                // ghostty's selection-clear-on-typing and scroll-to-bottom =
                // keystroke, once the state is no longer borrowed (clearing
                // the selection updates the Copy action).
                if let Some(surface) = typed {
                    surface.clear_selection();
                    surface.scroll(Scroll::Bottom);
                }
            }
            KeyResult::Handled(effects) => {
                drop(st);
                self.apply(effects);
                self.queue_reconcile();
            }
        }
        self.schedule_tick();
    }

    /// A pane got its size: start its program, or resize it.
    fn resized(self: &Rc<Self>, pane: PaneId, cols: u16, rows: u16, cell: (u32, u32)) {
        let mut st = self.state.borrow_mut();
        let st = &mut *st;
        let Some(p) = st.panes.get_mut(&pane) else { return };
        match &p.io {
            Some(io) => {
                io.shared.term.lock().resize(cols, rows);
                let _ = io.pty.resize(cols, rows, cell);
                p.surface.resize_copy_mode(cols, rows);
            }
            None => self.spawn(st, pane, cols, rows, cell),
        }
        self.queue_geometry();
    }

    /// What a new pane made from `parent` (by splitting it, with `split`)
    /// starts, the profile that is, and whether it waits for its profile to
    /// be chosen: `-e`'s program, the profile the palette chose, with
    /// split.inherit-profile the profile of the pane split, else as the
    /// profiles say (the default for a restored pane), else the configured
    /// command.
    fn start_of(&self, parent: Option<PaneId>, restored: bool, split: bool) -> (Option<Program>, Option<Profile>, bool) {
        if let Some(argv) = self.app.take_command() {
            return (Some(Program::Argv(argv)), None, false);
        }
        let config = self.app.config();
        let (profiles, default) = crate::profiles::profiles(&config);
        let inherited = (split && config.split_inherit_profile)
            .then(|| parent.and_then(|parent| self.state.borrow().panes.get(&parent)?.profile.clone()))
            .flatten();
        let profile = match (self.next_profile.borrow_mut().take(), inherited) {
            (Some(profile), _) => Some(profile),
            (None, Some(profile)) => Some(profile),
            (None, None) => match crate::profiles::start(profiles.len(), default, restored) {
                crate::profiles::Start::Configured => None,
                crate::profiles::Start::Profile(i) => profiles.get(i).cloned(),
                crate::profiles::Start::Choice => return (None, None, true),
            },
        };
        let program = profile.as_ref().map(|p| p.program_in(self.app.reported_dir(parent).as_deref()));
        (program, profile, false)
    }

    /// Starts the pane's program in a `cols` x `rows` terminal of `cell`
    /// pixel cells, once its profile is chosen.
    fn spawn(&self, st: &mut State, pane: PaneId, cols: u16, rows: u16, cell: (u32, u32)) {
        if let Some(coming) = st.coming.remove(&pane) {
            self.start_coming(st, pane, coming, (cols, rows, cell));
            return;
        }
        let Some(p) = st.panes.get_mut(&pane) else { return };
        if let Some(size) = &mut p.choosing {
            *size = Some((cols, rows, cell));
            return;
        }
        let config = self.app.config();
        let program = match (p.program.take(), &config.command) {
            (Some(program), _) => program,
            (None, None) => Program::LoginShell,
            (None, Some(ConfigCommand::Shell(line))) => Program::ShellCommand(line.clone()),
            (None, Some(ConfigCommand::Direct(words))) => Program::Argv(words.iter().map(OsString::from).collect()),
        };
        let blink = config.cursor_style_blink.unwrap_or(true);
        let pty = match Pty::spawn(program, blink, cols, rows, cell, &p.cwd) {
            Ok(pty) => pty,
            Err(err) => {
                eprintln!("tapust: cannot start a shell: {err}");
                return;
            }
        };
        let io = match PaneIo::start(pty, self.new_terminal(cols, rows), move || mainloop::call(move || crate::app::wake(pane))) {
            Ok(io) => io,
            Err(err) => {
                eprintln!("tapust: cannot start the pane's I/O: {err}");
                return;
            }
        };
        if let Some(name) = io.pty.foreground_name() {
            st.session.set_auto_name(pane, &name);
        }
        p.surface.attach(io.shared.clone());
        p.io = Some(io);
    }

    /// A terminal for a pane's program, with the configured defaults.
    fn new_terminal(&self, cols: u16, rows: u16) -> term::Terminal {
        let config = self.app.config();
        let mut terminal = term::Terminal::new(cols, rows, config.scrollback_lines);
        terminal.set_default_palette(config.term_palette());
        terminal.set_default_cursor(config.cursor_style, config.cursor_style_blink);
        terminal
    }

    /// The panes whose programs run, as `list` gives them, with the
    /// programs waiting aside for tmux.
    pub fn handoff_panes(&self) -> Vec<crate::control::PaneInfo> {
        let st = self.state.borrow();
        let running = st.panes.values().filter_map(|p| Some((p, p.io.as_ref()?))).filter(|(_, io)| io.shared.exited.get().is_none());
        running
            .map(|(p, io)| {
                let (cols, rows) = {
                    let term = io.shared.term.lock();
                    (term.cols(), term.rows())
                };
                let name = io.pty.foreground_name().unwrap_or_default();
                let title = p.title_override.clone().unwrap_or_else(|| p.title.clone());
                crate::control::PaneInfo { pid: io.pty.pid(), cols, rows, name, title }
            })
            .chain(tmux::held_panes(&st))
            .collect()
    }

    /// Stops the pane running `pid` for another process, with what that
    /// needs to go on with it; None if no pane of this window runs it.
    pub fn give_pane(&self, pid: u32) -> Option<Result<crate::pty::Handoff, String>> {
        let mut st = self.state.borrow_mut();
        if let Some(given) = tmux::give(&mut st, pid) {
            return Some(given);
        }
        let io = st.panes.values_mut().find_map(|p| p.io.as_mut().filter(|io| io.pty.pid() == pid))?;
        if io.shared.exited.get().is_some() {
            return Some(Err(format!("the program of {pid} ended")));
        }
        Some(io.hand_over().map_err(|err| err.to_string()))
    }

    /// Ends the handoff of the pane running `pid`: taken, the pane closes
    /// without hanging up its program; else it goes on. False if no pane of
    /// this window runs it.
    pub fn settle_pane(self: &Rc<Self>, pid: u32, taken: bool) -> bool {
        if self.settle_away(pid, taken) {
            return true;
        }
        let mut st = self.state.borrow_mut();
        let found = st.panes.iter_mut().find(|(_, p)| p.io.as_ref().is_some_and(|io| io.pty.pid() == pid));
        let Some((&pane, p)) = found else { return false };
        if !taken {
            if let Some(io) = &mut p.io
                && let Err(err) = io.resume(move || mainloop::call(move || crate::app::wake(pane)))
            {
                eprintln!("tapust: cannot go on with the pane: {err}");
            }
            return true;
        }
        if let Some(io) = p.io.take() {
            io.release();
        }
        drop(st);
        self.close_pane(pane);
        true
    }

    /// The size the window opens at: window-width x window-height cells and
    /// the padding, with the tab bar (ghostty's initial_size), else
    /// winit's default.
    fn initial_size(&self, (cw, ch): (u32, u32), _scale: f64, (pad_x, pad_y): (u32, u32)) {
        let config = self.app.config();
        if config.window_width == 0 || config.window_height == 0 {
            return;
        }
        let bar = if config.window_show_tab_bar == ShowTabBar::Always { ch } else { 0 };
        let size = (config.window_width * cw + pad_x, config.window_height * ch + pad_y + bar);
        match self.window() {
            Some(window) => {
                let _ = window.request_inner_size(PhysicalSize::new(size.0, size.1));
            }
            None => self.initial_size.set(Some(size)),
        }
    }

    /// Starts the program of a new window's first pane before the window is
    /// shown, in the grid it is likely to get (window-width x window-height,
    /// else what the default size holds), so that it starts while the
    /// window and the GPU are set up; the pane's first size gives it its size.
    pub fn start_early(&self) {
        let pane = {
            let st = self.state.borrow();
            let mut waiting = st.panes.iter().filter(|(_, p)| p.io.is_none());
            match (waiting.next(), waiting.next()) {
                (Some((&pane, _)), None) => pane,
                _ => return,
            }
        };
        let Some(surface) = self.state.borrow().panes.get(&pane).map(|p| p.surface.clone()) else { return };
        let config = self.app.config();
        let scale = surface.scale();
        let device = |px: f64| (px * scale).round() as u32;
        let Some(estimate) = surface.estimate(device(800.0), device(600.0)) else { return };
        let (cols, rows) = if config.window_width != 0 && config.window_height != 0 {
            // The window opens in that size then, not resized once shown.
            self.initial_size(estimate.cell, scale, estimate.padding);
            (config.window_width as u16, config.window_height as u16)
        } else {
            estimate.grid
        };
        let mut st = self.state.borrow_mut();
        self.spawn(&mut st, pane, cols, rows, estimate.cell);
    }

    /// The pane's terminal changed or its process exited.
    pub fn wake(self: &Rc<Self>, pane: PaneId) {
        let mut st = self.state.borrow_mut();
        let Some(p) = st.panes.get_mut(&pane) else { return };
        let Some(io) = &p.io else { return };
        // News from here on wakes this again.
        io.shared.news.store(false, std::sync::atomic::Ordering::Release);
        let exit = io.shared.exited.get().copied().filter(|_| !p.child_exited);
        let (title, pwd, bell, messages) = {
            let mut term = io.shared.term.lock();
            (term.title().to_owned(), term.reported_cwd().map(str::to_owned), term.take_bell(), term.take_messages())
        };
        p.child_exited |= exit.is_some();
        p.surface.output();
        p.surface.refresh_search();
        p.surface.queue_render();
        p.surface.update_cursor();
        let surface = p.surface.clone();
        let mut changed = pwd != p.pwd;
        p.pwd = pwd;
        if title != p.title {
            p.title = title.clone();
            st.session.set_pane_title(pane, &title);
            changed = true;
        }
        drop(st);
        if bell {
            self.ring_bell(pane, &surface);
        }
        for message in messages {
            match message {
                term::Message::DesktopNotification { title, body } => self.app.desktop_notification(&surface, &title, &body),
                term::Message::ProgressReport(report) => surface.set_progress_report(report),
                term::Message::StartCommand => surface.start_command(),
                term::Message::StopCommand(_) => {
                    if surface.stop_command() {
                        self.ring_bell(pane, &surface);
                    }
                }
            }
        }
        if changed {
            self.queue_reconcile();
        }
        if let Some(exit) = exit {
            if self.tmux_ended(pane) {
                return;
            }
            self.child_exited(pane, &surface, exit);
        }
    }

    /// ghostty's Surface.childExited with wait-after-command = false: a
    /// failing child that exited within abnormal-command-exit-runtime keeps
    /// its surface with the banner; any other exit closes the surface.
    fn child_exited(self: &Rc<Self>, pane: PaneId, surface: &Surface, exit: ChildExit) {
        surface.show_child_exited(exit.code);
        if exit.runtime.as_millis() <= theme::ABNORMAL_EXIT_RUNTIME.as_millis() && exit.code != 0 {
            return;
        }
        self.close_pane(pane);
    }

    /// ghostty's close-request of a surface whose child exited: it closes
    /// without confirmation.
    fn close_pane(self: &Rc<Self>, pane: PaneId) {
        let effects = self.state.borrow_mut().session.pane_exited(pane);
        self.apply(effects);
        self.queue_reconcile();
    }

    /// ghostty's surfacePresentRequest: the notification's surface gets its
    /// tab selected, the focus and the window raised.
    pub fn present_surface(self: &Rc<Self>, id: u64) -> bool {
        let found = {
            let st = self.state.borrow();
            let surface = st.panes.values().find(|p| p.surface.id == id).map(|p| p.surface.clone());
            surface.and_then(|surface| {
                let window = st.session.windows().into_iter().find(|w| w.panes.iter().any(|q| q.pane == surface.pane))?;
                Some((surface, window))
            })
        };
        let Some((surface, window)) = found else { return false };
        // A pane hidden by a zoomed split cannot be presented.
        let zoomed = self.state.borrow().session.tree(window.index).and_then(|(_, zoomed, _)| zoomed);
        if zoomed.is_some_and(|z| z != surface.pane) {
            return false;
        }
        self.command(Command::SelectWindow(window.index));
        let effects = self.state.borrow_mut().session.focus_pane(surface.pane);
        self.apply(effects);
        self.queue_reconcile();
        if let Some(window) = self.window() {
            window.focus_window();
        }
        true
    }

    /// Whether the pane is shown: in its window's tab and not behind a zoomed one.
    pub fn shown_panes(&self) -> Vec<PaneId> {
        let st = self.state.borrow();
        let mut shown = Vec::new();
        for info in st.session.windows() {
            if let Some((tree, zoomed, _)) = st.session.tree(info.index) {
                match zoomed {
                    Some(pane) => shown.push(pane),
                    None => tree.leaves(&mut shown),
                }
            }
        }
        shown
    }

    fn update_names(self: &Rc<Self>) {
        let mut st = self.state.borrow_mut();
        let before = st.session.generation();
        let names: Vec<(PaneId, String)> =
            st.panes.iter().filter_map(|(&id, p)| p.io.as_ref().and_then(|io| io.pty.foreground_name()).map(|n| (id, n))).collect();
        for (id, name) in names {
            st.session.set_auto_name(id, &name);
        }
        let changed = st.session.generation() != before;
        drop(st);
        if changed {
            self.queue_reconcile();
        }
    }

    fn schedule_tick(self: &Rc<Self>) {
        self.sync_ime();
        let mut st = self.state.borrow_mut();
        if let Some(old) = st.tick.take() {
            old.remove();
        }
        let Some(deadline) = st.session.deadline() else { return };
        let weak = Rc::downgrade(self);
        let delay = deadline.saturating_duration_since(Instant::now());
        st.tick = Some(mainloop::timeout_once(delay, move || {
            let Some(win) = weak.upgrade() else { return };
            let mut st = win.state.borrow_mut();
            st.tick = None;
            st.session.tick(Instant::now());
            drop(st);
            win.queue_reconcile();
            win.schedule_tick();
        }));
    }

    /// After the prefix, until tmux's key tables are back at the root,
    /// keys are commands: the input method is off then and they come as
    /// they are pressed, so that a key held down repeats as one. An input
    /// method that has the keyboard (fcitx5) commits a printable key as text
    /// and repeats it as more text, which tmux takes as new keys past the
    /// repeat time. (The GTK version took each key before the input method.)
    fn sync_ime(&self) {
        let on = !self.state.borrow().session.awaits_binding();
        if self.ime_on.replace(on) != on
            && let Some(window) = self.window()
        {
            window.set_ime_allowed(on);
        }
    }

    /// Carries out the model's effects.
    pub fn apply(self: &Rc<Self>, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Spawn { pane, parent, inherit_cwd, split } => {
                    let (points, cwd) = self.app.origin(parent, inherit_cwd);
                    // A restored pane's directory, while it is still there.
                    let restored = self.app.take_restored_cwd(pane);
                    let is_restored = restored.is_some();
                    let cwd = restored.filter(|dir| dir.is_dir()).unwrap_or(cwd);
                    self.app.set_owner(pane, self);
                    let weak = Rc::downgrade(&self.app);
                    let handler: surface::Handler = Rc::new(move |event| weak.upgrade().is_some_and(|app| app.handle(pane, event)));
                    let scale = self.geometry.borrow().scale;
                    let surface = Surface::new(pane, self.app.config(), points, scale, handler);
                    let (program, profile, choosing) = self.start_of(parent, is_restored, split);
                    // A program taken back from tmux starts there instead.
                    let choosing = choosing && !self.state.borrow().coming.contains_key(&pane);
                    let pane_state = Pane {
                        surface,
                        io: None,
                        cwd,
                        program,
                        profile,
                        choosing: choosing.then_some(None),
                        title: String::new(),
                        title_override: None,
                        pwd: None,
                        child_exited: false,
                    };
                    self.state.borrow_mut().panes.insert(pane, pane_state);
                    if choosing {
                        self.choose_profile(pane);
                    }
                }
                Effect::Destroy { pane } => {
                    self.app.forget_owner(pane);
                    self.state.borrow_mut().panes.remove(&pane);
                    self.pane_left(pane);
                    if self.grab.get() == Some(pane) {
                        self.grab.set(None);
                    }
                }
                Effect::Key { pane, key } => {
                    if let Some(io) = self.state.borrow().panes.get(&pane).and_then(|p| p.io.as_ref()) {
                        let app_cursor = io.shared.term.lock().modes().app_cursor;
                        let mut bytes = Vec::new();
                        input::encode(key, None, app_cursor, &mut bytes);
                        io.shared.write(&bytes);
                    }
                }
                Effect::ResizeSplit { pane, horizontal, cells } => self.resize_split(pane, horizontal, cells),
                Effect::CopyMode { pane, search } => {
                    let surface = self.state.borrow().panes.get(&pane).map(|p| p.surface.clone());
                    let keys = self.app.mode_keys();
                    // A pane that has no terminal yet has no screen to copy.
                    if !surface.is_some_and(|s| s.enter_copy_mode(keys, search)) {
                        let result = CopyResult { cancel: true, ..CopyResult::default() };
                        self.state.borrow_mut().session.copy_result(pane, result);
                    }
                }
                Effect::CopyCommand { pane, command, count } => {
                    let surface = self.state.borrow().panes.get(&pane).map(|p| p.surface.clone());
                    let Some(result) = surface.and_then(|s| s.copy_command(&command, count)) else { continue };
                    // tmux's set-clipboard external: the copy reaches the
                    // outer terminal's clipboard too.
                    if let Some(Copied::New(data) | Copied::Append(data)) = &result.copied {
                        self.set_clipboard(&String::from_utf8_lossy(data));
                    }
                    self.state.borrow_mut().session.copy_result(pane, result);
                }
                Effect::Paste { pane, data, bracket } => self.paste_buffer(pane, &data, bracket),
                // ghostty's tabViewNPages: the window closes with its last
                // tab, unless the tab overview is open.
                Effect::Exit => {
                    if matches!(&*self.modal.borrow(), Some(Modal::List(List { kind: ListKind::TabOverview, .. }))) {
                        self.session_ended.set(true);
                    } else {
                        self.close_later();
                    }
                }
            }
        }
    }

    /// ghostty's resizeSplit: resize from the ratio a clamped split shows,
    /// then move by the amount as a share of the tab's size.
    fn resize_split(self: &Rc<Self>, pane: PaneId, horizontal: bool, cells: i32) {
        let Some(surface) = self.state.borrow().panes.get(&pane).map(|p| p.surface.clone()) else { return };
        let (area, divider) = {
            let g = self.geometry.borrow();
            let split = g.ancestors.get(&pane).and_then(|path| path.iter().rev().find(|(_, h)| *h == horizontal).copied());
            let divider = split.and_then(|(index, _)| g.dividers.iter().find(|d| d.index == index)).copied();
            (g.area, divider)
        };
        // The GTK version's ClampedToTree (ghostty's syncSplitRatio): a ratio
        // past a side's smallest size goes back to the nearest place the
        // divider can be, so that the resize starts from there. Not to where
        // the divider is drawn, which lags the tree until the next layout and
        // during a transition: a key's repeats would each start over from it.
        if let Some(d) = divider
            && let Some(ratio) = self.tree_ratio(self.current_window_id(), d.index)
        {
            let space = f64::from(d.length.saturating_sub(1).max(1));
            let desired = (ratio * space).round();
            let clamped = desired.clamp(f64::from(d.min), f64::from(d.min.max(d.max)));
            if clamped != desired {
                self.set_ratio(self.current_window_id(), d.index, clamped / space);
            }
        }
        let (width, height) = (area.2, area.3);
        if width == 0 || height == 0 {
            return;
        }
        // tmux counts cells, which are taller than wide; here a cell is the
        // cell's width either way, or split-resize-step for pain-control's
        // five, so that both directions move as far.
        let scale = surface.scale();
        let amount = match self.app.config().split_resize_step {
            Some(step) => step * f64::from(cells) / 5.0 * scale,
            None => f64::from(cells) * f64::from(surface.cell_size().unwrap_or((1, 1)).0),
        }
        .round();
        let delta = amount / f64::from(if horizontal { width } else { height });
        let effects = self.state.borrow_mut().session.resize_split(pane, horizontal, delta);
        self.apply(effects);
        self.queue_reconcile();
    }

    fn tree_ratio(&self, id: u32, index: usize) -> Option<f64> {
        let st = self.state.borrow();
        let info = st.session.windows().into_iter().find(|w| w.id == id)?;
        let (tree, _, _) = st.session.tree(info.index)?;
        let (mut ratios, mut shape) = (Vec::new(), Vec::new());
        tree_ratios(tree, &mut ratios, &mut shape);
        ratios.get(index).copied()
    }

    /// Writes a split's ratio to the tree of tmux window `id`.
    fn set_ratio(&self, id: u32, index: usize, ratio: f64) {
        let Ok(mut st) = self.state.try_borrow_mut() else { return };
        let Some(info) = st.session.windows().into_iter().find(|w| w.id == id) else { return };
        st.session.set_ratio(info.index, index, ratio);
        // The divider shows the new ratio at once: no transition to it.
        let tree = st.session.tree(info.index).map(|(t, _, _)| t.clone());
        drop(st);
        if let Some(tree) = tree
            && let Some(r) = self.ratios.borrow_mut().get_mut(&id)
        {
            r.target.clear();
            r.shape.clear();
            tree_ratios(&tree, &mut r.target, &mut r.shape);
            r.transitions = vec![None; r.target.len()];
        }
    }

    pub fn queue_reconcile(self: &Rc<Self>) {
        if self.reconcile_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        mainloop::idle_once(move || {
            if let Some(win) = weak.upgrade() {
                win.reconcile_pending.set(false);
                win.reconcile();
            }
        });
    }

    fn queue_geometry(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        mainloop::idle_once(move || {
            if let Some(win) = weak.upgrade() {
                win.report_geometry();
            }
        });
    }

    /// Tells the model where the current window's panes are (tmux's
    /// directional selection uses them), in device pixels of the tab.
    fn report_geometry(&self) {
        let Ok(mut st) = self.state.try_borrow_mut() else { return };
        let index = st.session.current();
        let Some(info) = st.session.windows().into_iter().find(|w| w.index == index) else { return };
        let g = self.geometry.borrow();
        let (ax, ay, aw, ah) = g.area;
        let area = Rect { x: 0, y: 0, w: aw, h: ah };
        let active = info.panes.iter().find(|p| p.active).and_then(|p| st.panes.get(&p.pane));
        let Some(grid) = active.and_then(|p| p.surface.grid(aw, ah)) else { return };
        let mut panes = Vec::new();
        for p in &info.panes {
            let Some(pane) = st.panes.get(&p.pane) else { continue };
            let Some(&(_, (x, y, w, h))) = g.panes.iter().find(|(id, _)| *id == p.pane) else { continue };
            let rect = Rect { x: (x - ax).max(0) as u32, y: (y - ay).max(0) as u32, w, h };
            let (cols, rows) = pane.io.as_ref().map_or((0, 0), |io| {
                let t = io.shared.term.lock();
                (t.cols(), t.rows())
            });
            panes.push((p.pane, rect, cols, rows));
        }
        st.session.set_geometry(index, area, grid, &panes);
    }

    /// Makes the window show the model: the tabs, the current tab's split
    /// tree laid out, its active pane focused, the title, and the prompt or
    /// message.
    pub fn reconcile(self: &Rc<Self>) {
        if self.closing.get() {
            return;
        }
        let windows = self.state.borrow().session.windows();
        // ghostty unmarks a tab that needed attention once selected.
        if let Some(active) = windows.iter().find(|w| w.active) {
            self.attention.borrow_mut().remove(&active.id);
        }
        self.attention.borrow_mut().retain(|id| windows.iter().any(|w| w.id == *id));
        self.ratios.borrow_mut().retain(|id, _| windows.iter().any(|w| w.id == *id));
        // The split state of every pane of every tab.
        {
            let st = self.state.borrow();
            for info in &windows {
                if let Some((tree, _, _)) = st.session.tree(info.index) {
                    let split = matches!(tree, Node::Split(_));
                    let mut leaves = Vec::new();
                    tree.leaves(&mut leaves);
                    for pane in leaves {
                        if let Some(p) = st.panes.get(&pane) {
                            p.surface.set_split(split);
                        }
                    }
                }
            }
        }
        self.relayout();
        self.sync_title();
        self.sync_focus();
        self.show_overlay();
        self.sync_copy_action();
        self.queue_geometry();
        self.dirty.set(true);
    }

    /// The tab bar shows: always, never, or with two tabs or more.
    fn tab_bar_shown(&self) -> bool {
        match self.app.config().window_show_tab_bar {
            ShowTabBar::Always => true,
            ShowTabBar::Never => false,
            ShowTabBar::Auto => self.state.borrow().session.windows().len() > 1,
        }
    }

    /// Lays the current tab out in the window and gives each of its panes
    /// its rectangle, following any divider on its way.
    fn relayout(self: &Rc<Self>) {
        let Some((size, scale)) = self.os.borrow().as_ref().map(|os| {
            let size = os.window.inner_size();
            ((size.width, size.height), os.window.scale_factor())
        }) else {
            return;
        };
        let bar = if self.tab_bar_shown() { self.app.ui_cell(scale).1 } else { 0 };
        let (bar_y, area_y) = match self.app.config().tab_bar_position {
            TabBarPosition::Top => (0, bar as i32),
            TabBarPosition::Bottom => (size.1.saturating_sub(bar) as i32, 0),
        };
        let area = (0, area_y, size.0, size.1.saturating_sub(bar));
        let mut geometry = Geometry { size, scale, tab_bar: bar, tab_bar_y: bar_y, area, ..Geometry::default() };
        let (tree, zoomed, id) = {
            let st = self.state.borrow();
            let index = st.session.current();
            let id = st.session.windows().into_iter().find(|w| w.index == index).map(|w| w.id);
            let Some((tree, zoomed, _)) = st.session.tree(index) else { return };
            (tree.clone(), zoomed, id)
        };
        let ratios = id.map(|id| self.shown_ratios(id, &tree)).unwrap_or_default();
        let panes: HashMap<PaneId, Rc<Surface>> =
            self.state.borrow().panes.iter().map(|(&id, p)| (id, p.surface.clone())).collect();
        let pane_min = |pane: PaneId| panes.get(&pane).map_or((1, 1), |s| s.min_size());
        match zoomed {
            Some(pane) => {
                geometry.panes.push((pane, area));
                geometry.ancestors.insert(pane, Vec::new());
            }
            None => place(&tree, area, &ratios, &mut 0, &mut Vec::new(), &pane_min, &mut geometry),
        }
        let placed: Vec<(Rc<Surface>, PixelRect)> =
            geometry.panes.iter().filter_map(|(id, rect)| Some((panes.get(id)?.clone(), *rect))).collect();
        *self.geometry.borrow_mut() = geometry;
        for (surface, rect) in placed {
            surface.place(rect, scale);
        }
        self.dirty.set(true);
    }

    /// The ratios the dividers of tab `id` show now: the tree's, or on the
    /// way to them over split-resize-transition.
    fn shown_ratios(&self, id: u32, tree: &Node) -> Vec<f64> {
        let (mut target, mut shape) = (Vec::new(), Vec::new());
        tree_ratios(tree, &mut target, &mut shape);
        let duration = self.app.config().split_resize_transition;
        let mut all = self.ratios.borrow_mut();
        let r = all.entry(id).or_default();
        if r.shape != shape {
            // Splits came or went: the dividers start where the tree has them.
            *r = Ratios { transitions: vec![None; target.len()], target: target.clone(), shape };
            return target;
        }
        let mut shown = Vec::with_capacity(target.len());
        for (i, &to) in target.iter().enumerate() {
            let current = match r.transitions[i] {
                Some(t) => eased(t, duration, r.target[i]).0,
                None => r.target[i],
            };
            if (to - r.target[i]).abs() > 0.001 {
                r.transitions[i] = (!duration.is_zero()).then_some(Transition { from: current, start: Instant::now() });
                r.target[i] = to;
            }
            let ratio = match r.transitions[i] {
                Some(t) => {
                    let (ratio, done) = eased(t, duration, to);
                    if done {
                        r.transitions[i] = None;
                    }
                    ratio
                }
                None => to,
            };
            shown.push(ratio);
        }
        shown
    }

    /// A divider is on its way to its ratio.
    fn transitioning(&self) -> bool {
        self.ratios.borrow().values().any(|r| r.transitions.iter().any(Option::is_some))
    }

    /// The active pane has the keyboard focus while the window has it and no
    /// dialog, list or menu takes the keys.
    fn sync_focus(self: &Rc<Self>) {
        let modal = self.modal.borrow().is_some();
        let (active, surfaces) = {
            let st = self.state.borrow();
            let active = st.session.active_pane();
            (active, st.panes.iter().map(|(&id, p)| (id, p.surface.clone())).collect::<Vec<_>>())
        };
        let focused = self.active.get() && !modal;
        for (id, surface) in surfaces {
            surface.set_focused(focused && id == active);
        }
    }

    /// ghostty's tab title: the title override, else the active pane's
    /// terminal title, else the application name; zoomed tabs get a magnifier.
    fn tab_title(&self, info: &mux::WindowInfo) -> String {
        let st = self.state.borrow();
        let active = info.panes.iter().find(|p| p.active).and_then(|p| st.panes.get(&p.pane));
        let title = Some(info.name.as_str())
            .filter(|n| info.renamed && !n.is_empty())
            .or_else(|| active.and_then(|p| p.title_override.as_deref()))
            .or_else(|| active.map(|p| p.title.as_str()).filter(|t| !t.is_empty()))
            .unwrap_or("tapust");
        let bell = active.is_some_and(|p| p.surface.bell_ringing());
        let mut shown = String::new();
        if bell {
            shown.push_str("\u{1F514} ");
        }
        if info.zoomed {
            shown.push_str("\u{1F50D} ");
        }
        shown.push_str(title);
        shown
    }

    /// The directory the tab's active pane reported, ghostty's tooltip.
    fn tab_pwd(&self, info: &mux::WindowInfo) -> Option<String> {
        let st = self.state.borrow();
        info.panes.iter().find(|p| p.active).and_then(|p| st.panes.get(&p.pane)).and_then(|p| p.pwd.clone())
    }

    /// The window's title: the override, else the current tab's title, and
    /// with window-subtitle the directory after it.
    fn title_text(&self) -> String {
        let windows = self.state.borrow().session.windows();
        let Some(info) = windows.iter().find(|w| w.active) else { return "tapust".to_owned() };
        let title = self.state.borrow().window_title_override.clone().unwrap_or_else(|| self.tab_title(info));
        let subtitle = match self.app.config().window_subtitle {
            Subtitle::False => None,
            Subtitle::WorkingDirectory => self.tab_pwd(info),
        };
        match subtitle {
            Some(dir) => format!("{title} \u{2014} {dir}"),
            None => title,
        }
    }

    fn sync_title(&self) {
        let title = self.title_text();
        if let Some(window) = self.window()
            && window.title() != title
        {
            window.set_title(&title);
        }
    }

    pub fn toast(&self, text: &str) {
        self.toasts.borrow_mut().push((text.to_owned(), Instant::now() + TOAST));
        self.dirty.set(true);
    }

    /// Shows tmux's prompt or message the way ghostty asks and tells:
    /// confirmations and the title and copy-mode prompts as dialogs,
    /// messages as toasts, and a prompt answered by keys in the active
    /// pane's copy-mode label.
    fn show_overlay(self: &Rc<Self>) {
        let overlay = self.state.borrow().session.overlay();
        if self.state.borrow().shown == overlay {
            return;
        }
        self.state.borrow_mut().shown = overlay.clone();
        let keys = match &overlay {
            Some(Overlay::Keys { prompt, text }) => Some(format!("{prompt}{text}")),
            _ => None,
        };
        let surfaces: Vec<(bool, Rc<Surface>)> = {
            let st = self.state.borrow();
            let active = st.session.active_pane();
            st.panes.iter().map(|(&id, p)| (id == active, p.surface.clone())).collect()
        };
        for (active, surface) in surfaces {
            surface.set_copy_prompt(if active { keys.clone() } else { None });
        }
        // A dialog of the model's that the model no longer asks goes away.
        let modal_asks_model = matches!(&*self.modal.borrow(), Some(Modal::Dialog(d)) if matches!(d.ask, Ask::Confirm | Ask::Prompt));
        if modal_asks_model && !matches!(overlay, Some(Overlay::Confirm { .. } | Overlay::Input { .. })) {
            self.close_modal();
        }
        match overlay {
            Some(Overlay::Message(text)) => self.toast(&text),
            Some(Overlay::Confirm { target, .. }) => {
                let (heading, body) = match target {
                    ConfirmTarget::Pane => ("Close Split?", "The currently running process in this split will be terminated."),
                    ConfirmTarget::Window => ("Close Tab?", "All terminal sessions in this tab will be terminated."),
                };
                self.show_modal(Modal::Dialog(close_dialog(Ask::Confirm, heading, body)));
            }
            Some(Overlay::Input { text, kind, .. }) => {
                let dialog = match kind {
                    InputKind::RenameSession => prompt_dialog(Ask::Prompt, "Rename Session", "Leave blank to restore the default title.", &text),
                    InputKind::RenameWindow => {
                        let title = self.title_initial(TitleTarget::Tab(self.current_window_id()));
                        prompt_dialog(Ask::Prompt, "Change Tab Title", "Leave blank to restore the default title.", &title)
                    }
                    InputKind::Search { forward, incremental, last } => {
                        let heading = if forward { "Search Down" } else { "Search Up" };
                        let mut dialog = prompt_dialog(Ask::Prompt, heading, "", &text);
                        if incremental {
                            dialog.incremental = Some(last);
                        }
                        dialog
                    }
                    InputKind::GotoLine => prompt_dialog(Ask::Prompt, "Go to Line", "", &text),
                };
                self.show_modal(Modal::Dialog(dialog));
            }
            Some(Overlay::Keys { .. }) | None => {}
        }
    }

    fn prompt_changed(self: &Rc<Self>, text: &str, prefix: char) {
        let effects = self.state.borrow_mut().session.prompt_changed(text, prefix, Instant::now());
        self.apply(effects);
        self.queue_reconcile();
    }

    fn answer(self: &Rc<Self>, reply: Option<&str>) {
        let effects = self.state.borrow_mut().session.answer(reply, Instant::now());
        self.apply(effects);
        self.queue_reconcile();
    }

    /// ghostty's tabViewClosePage: closes the tab of window `id` at once
    /// unless one of its panes needs confirmation.
    fn close_tab(self: &Rc<Self>, id: u32) {
        if !self.window_needs_confirm(id) {
            self.kill_window(id);
            return;
        }
        self.show_modal(Modal::Dialog(close_dialog(
            Ask::CloseTab(id),
            "Close Tab?",
            "All terminal sessions in this tab will be terminated.",
        )));
    }

    fn kill_window(self: &Rc<Self>, id: u32) {
        let effects = self.state.borrow_mut().session.kill_window_id(id);
        self.apply(effects);
        self.queue_reconcile();
    }

    /// ghostty's needsConfirmQuit: a live process, which with
    /// confirm-close-surface = true is not sitting at its shell prompt.
    fn pane_needs_confirm(&self, pane: PaneId) -> bool {
        let confirm = self.app.config().confirm_close_surface;
        let st = self.state.borrow();
        st.panes.get(&pane).and_then(|p| p.io.as_ref()).is_some_and(|io| {
            let alive = io.shared.exited.get().is_none();
            match confirm {
                ConfirmClose::False => false,
                ConfirmClose::Always => alive,
                ConfirmClose::True => alive && !io.shared.term.lock().cursor_at_prompt(),
            }
        })
    }

    fn window_needs_confirm(&self, id: u32) -> bool {
        let windows = self.state.borrow().session.windows();
        let panes: Vec<PaneId> = windows.iter().filter(|w| w.id == id).flat_map(|w| w.panes.iter().map(|p| p.pane)).collect();
        panes.into_iter().any(|p| self.pane_needs_confirm(p))
    }

    pub fn needs_confirm(&self) -> bool {
        let panes: Vec<PaneId> = self.state.borrow().panes.keys().copied().collect();
        panes.into_iter().any(|p| self.pane_needs_confirm(p))
    }

    /// ghostty's close-split: asks only when the pane needs it.
    fn confirm_close_split(self: &Rc<Self>) {
        let pane = self.state.borrow().session.active_pane();
        if !self.pane_needs_confirm(pane) {
            self.command(Command::KillPane);
            return;
        }
        self.show_modal(Modal::Dialog(close_dialog(
            Ask::CloseSplit,
            "Close Split?",
            "The currently running process in this split will be terminated.",
        )));
    }

    /// ghostty's windowCloseRequest: asks before closing a window with a
    /// pane that needs it. The window closes with its session.
    pub fn close_request(self: &Rc<Self>) {
        if !self.needs_confirm() {
            self.close();
            return;
        }
        self.show_modal(Modal::Dialog(close_dialog(
            Ask::CloseWindow,
            "Close Window?",
            "All terminal sessions in this window will be terminated.",
        )));
    }

    /// The application's quit asks in this window.
    pub fn ask_quit(self: &Rc<Self>) {
        self.show_modal(Modal::Dialog(close_dialog(Ask::Quit, "Quit tapust?", "All terminal sessions will be terminated.")));
    }

    /// kill-session, and the window goes even if its session had ended.
    pub fn close(self: &Rc<Self>) {
        let effects = self.state.borrow_mut().session.kill();
        self.apply(effects.into_iter().filter(|e| *e != Effect::Exit).collect());
        self.close_later();
    }

    /// The window goes once the event being handled is over: a drag that
    /// emptied the session is still using it.
    fn close_later(self: &Rc<Self>) {
        self.closing.set(true);
        let weak = Rc::downgrade(self);
        mainloop::idle_once(move || {
            if let Some(win) = weak.upgrade() {
                for timer in win.timers.take() {
                    timer.remove();
                }
                if let Some(tick) = win.state.borrow_mut().tick.take() {
                    tick.remove();
                }
                win.app.remove_window(&win);
                win.os.borrow_mut().take();
            }
        });
    }

    /// ghostty's TitleDialog initial value: the target's title override, else
    /// the title it shows now.
    fn title_initial(&self, target: TitleTarget) -> String {
        match target {
            TitleTarget::Tab(id) => {
                let windows = self.state.borrow().session.windows();
                let Some(info) = windows.iter().find(|w| w.id == id) else { return String::new() };
                if info.renamed && !info.name.is_empty() { info.name.clone() } else { self.tab_title(info) }
            }
            TitleTarget::Window => {
                let over = self.state.borrow().window_title_override.clone();
                over.unwrap_or_else(|| self.window().map(|w| w.title()).unwrap_or_default())
            }
            TitleTarget::Surface => {
                let st = self.state.borrow();
                let pane = &st.panes[&st.session.active_pane()];
                pane.title_override.clone().unwrap_or_else(|| pane.title.clone())
            }
        }
    }

    /// ghostty's TitleDialog for a tab, the window or the focused surface.
    fn title_dialog(self: &Rc<Self>, target: TitleTarget) {
        let heading = match target {
            TitleTarget::Tab(_) => "Change Tab Title",
            TitleTarget::Window => "Change Window Title",
            TitleTarget::Surface => "Change Terminal Title",
        };
        let initial = self.title_initial(target);
        let dialog = prompt_dialog(Ask::Title(target), heading, "Leave blank to restore the default title.", &initial);
        self.show_modal(Modal::Dialog(dialog));
    }

    fn set_title(self: &Rc<Self>, target: TitleTarget, text: &str) {
        let value = Some(text.to_owned()).filter(|t| !t.is_empty());
        match target {
            TitleTarget::Tab(id) => self.state.borrow_mut().session.rename_window_id(id, text),
            TitleTarget::Window => self.state.borrow_mut().window_title_override = value,
            TitleTarget::Surface => {
                let mut st = self.state.borrow_mut();
                let active = st.session.active_pane();
                if let Some(p) = st.panes.get_mut(&active) {
                    p.title_override = value;
                }
            }
        }
        self.queue_reconcile();
    }

    fn active_io<R>(&self, f: impl FnOnce(&PaneIo<term::Terminal>) -> R) -> Option<R> {
        let st = self.state.borrow();
        st.panes.get(&st.session.active_pane()).and_then(|p| p.io.as_ref()).map(f)
    }

    fn active_surface(&self) -> Option<Rc<Surface>> {
        let st = self.state.borrow();
        st.panes.get(&st.session.active_pane()).map(|p| p.surface.clone())
    }

    /// ghostty's copy_to_clipboard: the surface's selection to the
    /// clipboard, with ghostty's toast; returns whether it had one.
    fn copy(&self, surface: &Surface) -> bool {
        let copied = surface.copy_selection(Clip::Clipboard);
        if copied {
            self.toast("Copied to clipboard");
        }
        copied
    }

    /// ghostty's clipboard write for a program's OSC 52, plain text only,
    /// with its toast: a copy-mode copy reaches the clipboard as tmux's
    /// set-clipboard sends it with OSC 52.
    fn set_clipboard(&self, text: &str) {
        clipboard::store(Clip::Clipboard, text, None);
        self.toast("Copied to clipboard");
    }

    /// tmux's paste-buffer: the buffer as it is to the pane's PTY, fenced
    /// when `bracket` (`-p`) and the pane's program asked for bracketed paste.
    fn paste_buffer(&self, pane: PaneId, data: &[u8], bracket: bool) {
        let st = self.state.borrow();
        let Some(p) = st.panes.get(&pane) else { return };
        // window_pane_exited
        if p.child_exited {
            drop(st);
            self.toast("Target pane has exited");
            return;
        }
        let Some(io) = &p.io else { return };
        let fenced = bracket && io.shared.term.lock().modes().bracketed_paste;
        let mut bytes = Vec::with_capacity(data.len() + 12);
        if fenced {
            bytes.extend_from_slice(b"\x1b[200~");
        }
        bytes.extend_from_slice(data);
        if fenced {
            bytes.extend_from_slice(b"\x1b[201~");
        }
        io.shared.write(&bytes);
    }

    /// ghostty's syncActions: Copy is enabled while the surface has a
    /// selection.
    fn sync_copy_action(&self) {
        let selected = self.active_surface().is_some_and(|s| s.has_selection());
        self.copy_enabled.set(selected);
    }

    /// ghostty's paste_from_clipboard, or paste_from_selection with the
    /// primary selection.
    fn paste(self: &Rc<Self>, from: Clip) {
        if let Some(text) = clipboard::load(from) {
            self.paste_text(&text, false);
        }
    }

    /// ghostty's completeClipboardPaste: with clipboard-paste-protection, an
    /// unbracketed paste with a line break (or a bracketed one with the end
    /// fence) waits for confirmation; the text is then encoded as xterm does
    /// and the view returns to the bottom.
    fn paste_text(self: &Rc<Self>, text: &str, allow_unsafe: bool) {
        let Some(bracketed) = self.active_io(|io| io.shared.term.lock().modes().bracketed_paste) else { return };
        let unsafe_paste = if bracketed { text.contains("\x1b[201~") } else { text.contains(['\r', '\n']) };
        if unsafe_paste && !allow_unsafe {
            self.confirm_paste(text);
            return;
        }
        let bytes = encode_paste(text, bracketed);
        self.active_io(|io| {
            let mut term = io.shared.term.lock();
            let offset = term.view_offset() as isize;
            term.scroll_view(-offset);
            drop(term);
            io.shared.write(&bytes);
        });
    }

    /// ghostty's ClipboardConfirmationDialog for an unsafe paste.
    fn confirm_paste(self: &Rc<Self>, text: &str) {
        let dialog = Dialog {
            ask: Ask::Paste(text.to_owned()),
            heading: "Warning: Potentially Unsafe Paste".to_owned(),
            body: "Pasting this text into the terminal may be dangerous as it looks like some commands may be executed."
                .to_owned(),
            text: Some((text.to_owned(), 0)),
            entry: None,
            buttons: vec![
                ButtonLabel { label: "Deny".to_owned(), tone: Tone::Suggested },
                ButtonLabel { label: "Allow".to_owned(), tone: Tone::Destructive },
            ],
            responses: vec!["cancel", "ok"],
            focus: 0,
            cancel: "cancel",
            incremental: None,
            text_max: 0,
        };
        self.show_modal(Modal::Dialog(dialog));
    }

    fn reset(&self) {
        // ghostty's reset action: a full reset, which also drops the selection.
        self.active_io(|io| io.shared.term.lock().full_reset());
        self.sync_copy_action();
        if let Some(surface) = self.active_surface() {
            surface.refresh_search();
            surface.queue_render();
        }
    }

    /// ghostty's clear_screen: erase the screen and the scrollback, and let
    /// the shell redraw its prompt.
    fn clear(&self) {
        self.active_io(|io| {
            io.shared.term.lock().feed(b"\x1b[H\x1b[2J\x1b[3J");
            io.shared.write(b"\x0c");
        });
        if let Some(surface) = self.active_surface() {
            surface.clear_selection();
        }
    }

    /// ghostty's context menu for the surface, at (`x`, `y`) in the window.
    fn context_menu(self: &Rc<Self>, at: (f64, f64)) {
        self.sync_copy_action();
        let notify = self.active_surface().is_some_and(|s| s.notify_next_command());
        let item = |label: &str, action, separated| {
            (MenuRow { label: label.to_owned(), enabled: true, checked: None, separated }, action)
        };
        let items = vec![
            (MenuRow { label: "Copy".to_owned(), enabled: self.copy_enabled.get(), checked: None, separated: false }, Action::Copy),
            item("Paste", Action::Paste, false),
            (
                MenuRow { label: "Notify on Next Command Finish".to_owned(), enabled: true, checked: Some(notify), separated: false },
                Action::NotifyOnNextCommandFinish,
            ),
            item("Clear", Action::Clear, true),
            item("Reset", Action::Reset, false),
            item("Change Title\u{2026}", Action::PromptSurfaceTitle, true),
            item("Split Up", Action::SplitUp, false),
            item("Split Down", Action::SplitDown, false),
            item("Split Left", Action::SplitLeft, false),
            item("Split Right", Action::SplitRight, false),
            item("Close Split", Action::CloseSplit, false),
            item("Change Tab Title\u{2026}", Action::PromptTabTitle, true),
            item("New Tab", Action::NewTab, false),
            item("Close Tab", Action::CloseTab, false),
            item("Change Window Title\u{2026}", Action::PromptWindowTitle, true),
            item("New Window", Action::NewWindow, false),
            item("Close Window", Action::CloseWindow, false),
            item("Open Configuration in OS Editor", Action::OpenConfig { new_window: false }, true),
            item("Open Configuration in New Window", Action::OpenConfig { new_window: true }, false),
            item("Reload Configuration", Action::ReloadConfig, false),
        ];
        self.show_modal(Modal::Menu(Menu { at, items, selected: None, tab: None }));
    }

    /// libadwaita's tab menu: the tab's title and closing it.
    fn tab_menu(self: &Rc<Self>, id: u32, at: (f64, f64)) {
        let item = |label: &str, action| (MenuRow { label: label.to_owned(), enabled: true, checked: None, separated: false }, action);
        let items = vec![item("Change Tab Title\u{2026}", Action::PromptTabTitle), item("Close Tab", Action::CloseTab)];
        self.show_modal(Modal::Menu(Menu { at, items, selected: None, tab: Some(id) }));
    }

    fn show_modal(self: &Rc<Self>, modal: Modal) {
        *self.modal.borrow_mut() = Some(modal);
        self.sync_focus();
        self.dirty.set(true);
    }

    fn close_modal(self: &Rc<Self>) {
        let closed = self.modal.borrow_mut().take();
        self.modal_ui.borrow_mut().take();
        self.sync_focus();
        self.dirty.set(true);
        // A new tab of the overview starts a session the ended one left.
        if self.session_ended.get() && self.state.borrow().session.windows().is_empty() {
            self.close_later();
        }
        // A pane whose profile list goes without a choice closes, as if its
        // program had exited.
        if let Some(Modal::List(List { kind: ListKind::Profiles(pane), .. })) = closed {
            self.close_pane(pane);
        }
    }

    /// A window event from winit.
    pub fn event(self: &Rc<Self>, event: WindowEvent) {
        match event {
            WindowEvent::RedrawRequested => self.draw(),
            WindowEvent::Resized(size) => {
                let gpu = self.app.gpu().ok();
                if let (Some(os), Some(gpu)) = (self.os.borrow_mut().as_mut(), gpu) {
                    os.surface.resize(&gpu, size.width.max(1), size.height.max(1));
                }
                self.relayout();
                self.queue_geometry();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(fonts) = self.app.ui_fonts(scale_factor)
                    && let Some(os) = self.os.borrow_mut().as_mut()
                {
                    os.ui.set_fonts(fonts.clone());
                    os.modal.set_fonts(fonts);
                }
                self.relayout();
            }
            WindowEvent::CloseRequested => self.close_request(),
            WindowEvent::Focused(focused) => {
                self.active.set(focused);
                if !focused {
                    self.held_key.clear();
                }
                if focused && let Some(window) = self.window() {
                    // ghostty's handleActiveState: an active window needs no attention.
                    window.request_user_attention(None);
                }
                self.sync_focus();
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.mods.set(mods.state());
                let m = mouse_mods(mods.state());
                for p in self.state.borrow().panes.values() {
                    p.surface.modifiers_changed(m);
                }
            }
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } => self.keyboard(&event),
            WindowEvent::Ime(ime) => self.ime(ime),
            WindowEvent::CursorMoved { position, .. } => self.pointer_moved((position.x, position.y)),
            WindowEvent::CursorEntered { .. } => self.app.offer_drop(self),
            WindowEvent::CursorLeft { .. } => {
                if self.drag.borrow().is_none() && self.grab.get().is_none() {
                    self.hover_scrollbar(None);
                    self.pointer.set(None);
                    self.dirty.set(true);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => self.mouse_button(state, button),
            WindowEvent::MouseWheel { delta, .. } => self.wheel(delta),
            _ => {}
        }
    }

    fn keyboard(self: &Rc<Self>, event: &KeyEvent) {
        if event.state != ElementState::Pressed {
            self.held_key.released(event.physical_key);
            return;
        }
        let repeat = self.held_key.pressed(event.physical_key, event.repeat);
        let press = Press::new(event, self.mods.get());
        let text = event.text.as_ref().map(|t| t.to_string()).filter(|t| !t.chars().any(char::is_control));
        if self.modal.borrow().is_some() {
            self.modal_key(&press, text);
            return;
        }
        let Some(surface) = self.active_surface() else { return };
        if surface.search_focused() && self.search_key(&surface, &press, text.as_deref()) {
            return;
        }
        let pane = surface.pane;
        // Text the layout composed (a dead key and a letter) goes as it is;
        // a key that types its own character goes as a key.
        let plain = !press.mods.intersects(ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SUPER);
        let own = key_char(&press.key).map(String::from);
        let commit = text.filter(|t| plain && Some(t) != own.as_ref() && !matches!(press.key, Key::Named(_)));
        self.key(pane, press, commit, repeat);
        self.dirty.set(true);
    }

    /// A key in the search box: GtkSearchEntry's keys, and the binding that
    /// opens the search selecting the query again. False lets the key go on.
    fn search_key(self: &Rc<Self>, surface: &Rc<Surface>, press: &Press, text: Option<&str>) -> bool {
        let shift = press.mods.contains(ModifiersState::SHIFT);
        let ctrl = press.mods.contains(ModifiersState::CONTROL);
        match &press.key {
            Key::Named(NamedKey::Escape) => surface.end_search(),
            Key::Named(NamedKey::Enter) => surface.navigate_search(!shift),
            Key::Character(c) if ctrl && c.eq_ignore_ascii_case("g") => surface.navigate_search(!shift),
            _ => {
                let bound = self.app.config().keybind.lookup(press).map(|b| b.binding);
                if bound == Some(Binding::StartSearch) {
                    surface.start_search();
                    return true;
                }
                let edit = surface.search.borrow_mut().entry.key(press);
                let changed = match edit {
                    Edit::Changed => true,
                    Edit::Moved => false,
                    Edit::Paste => {
                        let pasted = clipboard::load(Clip::Clipboard).unwrap_or_default();
                        surface.search.borrow_mut().entry.insert(&pasted);
                        true
                    }
                    Edit::Copy => {
                        if let Some(text) = surface.search.borrow().entry.selected() {
                            clipboard::store(Clip::Clipboard, text, None);
                        }
                        false
                    }
                    Edit::Ignored => match text {
                        Some(text) if !ctrl && !press.mods.contains(ModifiersState::ALT) => {
                            surface.search.borrow_mut().entry.insert(text);
                            true
                        }
                        _ => return bound.is_none() && !ctrl && !press.mods.contains(ModifiersState::ALT),
                    },
                };
                if changed {
                    let query = surface.search.borrow().entry.text().to_owned();
                    surface.run_search(&query);
                }
                surface.queue_render();
            }
        }
        true
    }

    fn ime(self: &Rc<Self>, ime: Ime) {
        let text_target = self.modal.borrow().is_some();
        match ime {
            Ime::Preedit(text, _) => {
                if !text_target && let Some(surface) = self.active_surface() {
                    if surface.search_focused() {
                        return;
                    }
                    surface.set_preedit(Some(text));
                }
            }
            Ime::Commit(text) => {
                if text_target {
                    self.modal_text(&text);
                } else if let Some(surface) = self.active_surface() {
                    surface.set_preedit(None);
                    if surface.search_focused() {
                        surface.search.borrow_mut().entry.insert(&text);
                        let query = surface.search.borrow().entry.text().to_owned();
                        surface.run_search(&query);
                    } else {
                        self.type_text(surface.pane, &text, false);
                    }
                }
            }
            Ime::Disabled => {
                if let Some(surface) = self.active_surface() {
                    surface.set_preedit(None);
                }
            }
            // winit enables a text input without its cursor area: the next
            // sync gives it again.
            Ime::Enabled => self.ime_area.set(None),
        }
        self.dirty.set(true);
    }

    /// Text typed into the open dialog's or list's entry.
    fn modal_text(self: &Rc<Self>, text: &str) {
        let changed = match &mut *self.modal.borrow_mut() {
            Some(Modal::Dialog(d)) => match &mut d.entry {
                Some(entry) => {
                    entry.insert(text);
                    true
                }
                None => false,
            },
            Some(Modal::List(list)) => {
                list.query.insert(text);
                true
            }
            _ => false,
        };
        if changed {
            self.modal_changed();
        }
    }

    /// The open entry's text changed: the list filters it, an incremental
    /// search follows it.
    fn modal_changed(self: &Rc<Self>) {
        let incremental = match &mut *self.modal.borrow_mut() {
            Some(Modal::List(list)) => {
                list.shown = palette::filter(&list.entries, list.query.text());
                list.selected = 0;
                list.scroll = 0;
                None
            }
            Some(Modal::Dialog(d)) if d.incremental.is_some() => d.entry.as_ref().map(|e| e.text().to_owned()),
            _ => None,
        };
        if let Some(text) = incremental {
            self.prompt_changed(&text, '=');
        }
        self.dirty.set(true);
    }

    /// A key while a dialog, list or menu is open.
    fn modal_key(self: &Rc<Self>, press: &Press, text: Option<String>) {
        let ctrl = press.mods.contains(ModifiersState::CONTROL);
        let shift = press.mods.contains(ModifiersState::SHIFT);
        let is = |named| press.key == Key::Named(named);
        let toggles_palette = self.app.config().keybind.lookup(press).map(|b| b.binding) == Some(Binding::ToggleCommandPalette);
        let mut modal = self.modal.borrow_mut();
        match modal.as_mut() {
            Some(Modal::Menu(menu)) => {
                let n = menu.items.len();
                let enabled = |i: usize| menu.items[i].0.enabled;
                if is(NamedKey::Escape) {
                    drop(modal);
                    self.close_modal();
                } else if is(NamedKey::ArrowDown) || is(NamedKey::ArrowUp) {
                    let step = if is(NamedKey::ArrowDown) { 1 } else { n - 1 };
                    let mut i = menu.selected.map_or(if step == 1 { n - 1 } else { 0 }, |i| i);
                    for _ in 0..n {
                        i = (i + step) % n;
                        if enabled(i) {
                            break;
                        }
                    }
                    menu.selected = Some(i);
                } else if (is(NamedKey::Enter) || is(NamedKey::Space))
                    && let Some(i) = menu.selected.filter(|&i| enabled(i))
                {
                    let (action, tab) = (menu.items[i].1, menu.tab);
                    drop(modal);
                    self.menu_chosen(action, tab);
                }
            }
            Some(Modal::List(list)) => {
                let count = list.shown.len();
                // Ctrl and a profile's number choose it at once.
                let numbered = match (&list.kind, &press.key) {
                    (ListKind::Profiles(_), Key::Character(c)) if ctrl => {
                        c.parse::<usize>().ok().filter(|n| (1..=9).contains(n) && *n <= list.entries.len())
                    }
                    _ => None,
                };
                if let Some(n) = numbered {
                    drop(modal);
                    self.list_chosen(n - 1);
                } else if is(NamedKey::Escape) || toggles_palette {
                    drop(modal);
                    self.close_modal();
                } else if is(NamedKey::ArrowDown) || is(NamedKey::ArrowUp) || is(NamedKey::PageDown) || is(NamedKey::PageUp) {
                    if count > 0 {
                        let page = list.fit.max(1) as i64;
                        let step = match &press.key {
                            Key::Named(NamedKey::ArrowDown) => 1,
                            Key::Named(NamedKey::ArrowUp) => -1,
                            Key::Named(NamedKey::PageDown) => page,
                            _ => -page,
                        };
                        let at = if step.abs() == 1 {
                            (list.selected as i64 + step).rem_euclid(count as i64)
                        } else {
                            (list.selected as i64 + step).clamp(0, count as i64 - 1)
                        };
                        list.selected = at as usize;
                        keep_in_view(list);
                    }
                } else if is(NamedKey::Enter) {
                    if let Some(&index) = list.shown.get(list.selected) {
                        drop(modal);
                        self.list_chosen(index);
                    }
                } else {
                    let edit = list.query.key(press);
                    let changed = match edit {
                        Edit::Changed => true,
                        Edit::Paste => {
                            list.query.insert(&clipboard::load(Clip::Clipboard).unwrap_or_default());
                            true
                        }
                        Edit::Ignored => match &text {
                            Some(text) if !ctrl => {
                                list.query.insert(text);
                                true
                            }
                            _ => false,
                        },
                        Edit::Moved | Edit::Copy => false,
                    };
                    drop(modal);
                    if changed {
                        self.modal_changed();
                    }
                }
            }
            Some(Modal::Dialog(d)) => {
                if is(NamedKey::Escape) {
                    let response = d.cancel;
                    drop(modal);
                    self.respond(response);
                } else if is(NamedKey::Enter) {
                    // Enter in a dialog with an entry gives its default, the
                    // last button; else the focused one.
                    let response = if d.entry.is_some() { d.responses[d.responses.len() - 1] } else { d.responses[d.focus] };
                    drop(modal);
                    self.respond(response);
                } else if is(NamedKey::Tab) || (d.entry.is_none() && (is(NamedKey::ArrowLeft) || is(NamedKey::ArrowRight))) {
                    let n = d.buttons.len();
                    let back = shift || is(NamedKey::ArrowLeft);
                    d.focus = if back { (d.focus + n - 1) % n } else { (d.focus + 1) % n };
                } else if d.text.is_some() && (is(NamedKey::ArrowDown) || is(NamedKey::ArrowUp)) {
                    let max = d.text_max;
                    if let Some((_, scroll)) = &mut d.text {
                        *scroll = if is(NamedKey::ArrowDown) { (*scroll + 1).min(max) } else { scroll.saturating_sub(1) };
                    }
                } else if let Some(entry) = &mut d.entry {
                    // tmux's incremental search: C-s and C-r go to the next
                    // match down or up, or bring back the last search.
                    if let (Some(last), true, Some(c)) = (&d.incremental, ctrl && !shift, key_char(&press.key)) {
                        let prefix = match c {
                            's' => Some('+'),
                            'r' => Some('-'),
                            _ => None,
                        };
                        if let Some(prefix) = prefix {
                            let text = entry.text().to_owned();
                            if text.is_empty() {
                                let last = last.clone();
                                entry.set_text(&last);
                                drop(modal);
                                self.dirty.set(true);
                            } else {
                                drop(modal);
                                self.prompt_changed(&text, prefix);
                            }
                            return;
                        }
                    }
                    let changed = match entry.key(press) {
                        Edit::Changed => true,
                        Edit::Paste => {
                            entry.insert(&clipboard::load(Clip::Clipboard).unwrap_or_default());
                            true
                        }
                        Edit::Copy => {
                            if let Some(text) = entry.selected() {
                                clipboard::store(Clip::Clipboard, text, None);
                            }
                            false
                        }
                        Edit::Ignored => match &text {
                            Some(text) if !ctrl => {
                                entry.insert(text);
                                true
                            }
                            _ => false,
                        },
                        Edit::Moved => false,
                    };
                    drop(modal);
                    if changed {
                        self.modal_changed();
                    }
                }
            }
            None => {}
        }
        self.dirty.set(true);
    }

    fn menu_chosen(self: &Rc<Self>, action: Action, tab: Option<u32>) {
        self.close_modal();
        match (action, tab) {
            (Action::PromptTabTitle, Some(id)) => self.title_dialog(TitleTarget::Tab(id)),
            (Action::CloseTab, Some(id)) => self.close_tab(id),
            _ => self.run_action(action),
        }
    }

    fn list_chosen(self: &Rc<Self>, index: usize) {
        let Some(Modal::List(list)) = self.modal.borrow_mut().take() else { return };
        self.close_modal();
        let run = list.entries[index].run;
        // The profile the list showed, also when the profiles were found
        // again since.
        let profile = match run {
            Run::Profile { profile, .. } | Run::ChooseProfile(profile) => list.profiles.get(profile).cloned(),
            _ => None,
        };
        // The profile list puts the profiles chosen most and lately first.
        if let Some(profile) = &profile {
            crate::profiles::chosen(&profile.name);
        }
        let pane = match list.kind {
            ListKind::Palette(pane) | ListKind::Profiles(pane) => Some(pane),
            ListKind::TabOverview => None,
        };
        // A new tab of the overview after the session ended starts a new one.
        if run == Run::Action(Action::NewTab) && self.session_ended.replace(false) {
            let (session, effects) = Session::new(self.app.server(), None);
            self.state.borrow_mut().session = session;
            self.apply(effects);
            self.queue_reconcile();
            return;
        }
        self.run_entry(pane, run, profile);
    }

    /// The dialog's answer.
    fn respond(self: &Rc<Self>, response: &str) {
        let Some(Modal::Dialog(d)) = self.modal.borrow_mut().take() else { return };
        self.close_modal();
        let ok = matches!(response, "ok" | "close");
        let text = d.entry.as_ref().map(|e| e.text().to_owned()).unwrap_or_default();
        match d.ask {
            Ask::Confirm => self.answer((response == "close").then_some("y")),
            Ask::Prompt => self.answer((response == "ok").then_some(text.as_str())),
            Ask::CloseSplit if ok => self.command(Command::KillPane),
            Ask::CloseTab(id) if ok => self.kill_window(id),
            Ask::CloseWindow if ok => self.close(),
            Ask::Quit if ok => self.app.close_all(),
            Ask::Title(target) if response == "ok" => self.set_title(target, &text),
            Ask::ConfigErrors if response == "reload" => self.app.reload_config(),
            Ask::Paste(text) if response == "ok" => self.paste_text(&text, true),
            _ => {}
        }
    }

    /// ghostty's ConfigErrorsDialog in this window, or its new text; none
    /// closes it.
    pub fn show_errors(self: &Rc<Self>, text: Option<String>) {
        let open = matches!(&*self.modal.borrow(), Some(Modal::Dialog(d)) if d.ask == Ask::ConfigErrors);
        match (open, text) {
            (true, None) => self.close_modal(),
            (true, Some(text)) => {
                if let Some(Modal::Dialog(d)) = &mut *self.modal.borrow_mut() {
                    d.text = Some((text, 0));
                }
                self.dirty.set(true);
            }
            (false, None) => {}
            (false, Some(text)) => {
                let dialog = Dialog {
                    ask: Ask::ConfigErrors,
                    heading: "Configuration Errors".to_owned(),
                    body: concat!(
                        "One or more configuration errors were found. Please review the errors below, ",
                        "and either reload your configuration or ignore these errors."
                    )
                    .to_owned(),
                    text: Some((text, 0)),
                    entry: None,
                    buttons: vec![
                        ButtonLabel { label: "Ignore".to_owned(), tone: Tone::Plain },
                        ButtonLabel { label: "Reload Configuration".to_owned(), tone: Tone::Suggested },
                    ],
                    responses: vec!["ignore", "reload"],
                    focus: 1,
                    cancel: "ignore",
                    incremental: None,
                    text_max: 0,
                };
                self.show_modal(Modal::Dialog(dialog));
            }
        }
    }

    pub fn has_errors_dialog(&self) -> bool {
        matches!(&*self.modal.borrow(), Some(Modal::Dialog(d)) if d.ask == Ask::ConfigErrors)
    }

    /// The pane under (`x`, `y`) in the window, with its rectangle.
    fn pane_at(&self, at: (f64, f64)) -> Option<(Rc<Surface>, PixelRect)> {
        let g = self.geometry.borrow();
        let &(pane, rect) = g.panes.iter().find(|(_, rect)| inside(*rect, at))?;
        Some((self.state.borrow().panes.get(&pane)?.surface.clone(), rect))
    }

    fn surface(&self, pane: PaneId) -> Option<Rc<Surface>> {
        self.state.borrow().panes.get(&pane).map(|p| p.surface.clone())
    }

    fn divider_at(&self, (x, y): (f64, f64)) -> Option<Divider> {
        let g = self.geometry.borrow();
        g.dividers.iter().copied().find(|d| {
            let (dx, dy, dw, dh) = d.rect;
            let grow = |r: (i32, i32, u32, u32)| {
                if d.horizontal {
                    (r.0 - DIVIDER_GRAB, r.1, r.2 + 2 * DIVIDER_GRAB as u32, r.3)
                } else {
                    (r.0, r.1 - DIVIDER_GRAB, r.2, r.3 + 2 * DIVIDER_GRAB as u32)
                }
            };
            inside(grow((dx, dy, dw, dh)), (x, y))
        })
    }

    /// The pointer is over this pane's scrollbar, or over none.
    fn hover_scrollbar(&self, pane: Option<PaneId>) {
        let old = self.scrollbar_over.replace(pane);
        if old != pane {
            for (id, over) in [(old, false), (pane, true)] {
                if let Some(surface) = id.and_then(|id| self.surface(id)) {
                    surface.set_scrollbar_over(over);
                }
            }
        }
    }

    fn set_cursor(&self, icon: CursorIcon) {
        if let Some(os) = self.os.borrow().as_ref()
            && os.cursor.replace(icon) != icon
        {
            os.window.set_cursor(icon);
        }
    }

    fn pointer_moved(self: &Rc<Self>, at: (f64, f64)) {
        self.pointer.set(Some(at));
        let mods = mouse_mods(self.mods.get());
        // A drag in progress takes the pointer.
        let drag_handled = self.drag_moved(at);
        if drag_handled {
            return;
        }
        if let Some(pane) = self.grab.get() {
            if let Some(surface) = self.surface(pane) {
                let (x, y, _, _) = surface.rect();
                surface.pointer_moved(at.0 - f64::from(x), at.1 - f64::from(y), mods);
            }
            return;
        }
        if let Some(Modal::Menu(menu)) = &mut *self.modal.borrow_mut() {
            let hit = self.modal_ui.borrow().as_ref().and_then(|c| c.hit_at(at.0, at.1));
            menu.selected = match hit {
                Some(Hit::Row(i)) => Some(i),
                _ => None,
            };
            self.dirty.set(true);
        }
        if self.modal.borrow().is_some() {
            self.hover_scrollbar(None);
            self.set_cursor(CursorIcon::Default);
            return;
        }
        // A divider takes the pointer before what is under it in the panes,
        // as GTK's paned does in the capture phase.
        if let Some(d) = self.divider_at(at) {
            self.hover_scrollbar(None);
            self.set_cursor(if d.horizontal { CursorIcon::ColResize } else { CursorIcon::RowResize });
            return;
        }
        let hit = self.ui.borrow().hit_at(at.0, at.1);
        self.hover_scrollbar(match hit {
            Some(Hit::Scrollbar(pane)) => Some(pane),
            _ => None,
        });
        if let Some(hit) = hit {
            let icon = match hit {
                Hit::SearchEntry(_) => CursorIcon::Text,
                Hit::DragHandle(_) => CursorIcon::Grab,
                _ => CursorIcon::Default,
            };
            if !matches!(hit, Hit::Scrollbar(_)) {
                self.set_cursor(icon);
                return;
            }
        }
        if let Some((surface, (x, y, _, _))) = self.pane_at(at) {
            surface.pointer_moved(at.0 - f64::from(x), at.1 - f64::from(y), mods);
            self.set_cursor(cursor_icon(surface.cursor()));
        }
    }

    /// Moves the drag in progress; false when there is none.
    fn drag_moved(self: &Rc<Self>, at: (f64, f64)) -> bool {
        let mut drag = self.drag.borrow_mut();
        let Some(d) = drag.as_mut() else { return false };
        let moved = |from: (f64, f64)| (at.0 - from.0).hypot(at.1 - from.1) >= DRAG_START;
        match d {
            Drag::Tab { id, from, dragging, out } => {
                if !*dragging && !moved(*from) {
                    return true;
                }
                *dragging = true;
                let (bar, bar_y, size) = {
                    let g = self.geometry.borrow();
                    (f64::from(g.tab_bar), f64::from(g.tab_bar_y), g.size)
                };
                let margin = bar.max(f64::from(self.app.ui_cell(1.0).1)) * 2.0;
                *out = at.1 < bar_y - margin || at.1 > bar_y + bar + margin || at.0 < -margin || at.0 > f64::from(size.0) + margin;
                if !*out {
                    // The tab goes where the pointer is among the tabs shown.
                    let id = *id;
                    let position = {
                        let ranges = self.tab_ranges.borrow();
                        ranges.iter().find(|(_, (_, x1))| at.0 < f64::from(*x1)).or(ranges.last()).map(|(i, _)| *i)
                    };
                    let from = self.state.borrow().session.windows().iter().position(|w| w.id == id);
                    drop(drag);
                    if let (Some(from), Some(position)) = (from, position)
                        && from != position
                    {
                        self.place_window(id, position);
                    }
                    self.set_cursor(CursorIcon::Grabbing);
                    return true;
                }
                self.set_cursor(CursorIcon::Grabbing);
            }
            Drag::Divider(divider) => {
                let along = if divider.horizontal { at.0 } else { at.1 };
                let space = divider.length.saturating_sub(1).max(1);
                let pos = (along - f64::from(divider.start)).round().clamp(f64::from(divider.min), f64::from(divider.max));
                let ratio = pos / f64::from(space);
                let index = divider.index;
                drop(drag);
                let id = self.current_window_id();
                self.set_ratio(id, index, ratio);
                self.relayout();
                self.queue_geometry();
            }
            Drag::Pane { pane, from, dragging } => {
                if !*dragging && !moved(*from) {
                    return true;
                }
                *dragging = true;
                let source = *pane;
                drop(drag);
                self.set_cursor(CursorIcon::Grabbing);
                let target = self.pane_at(at);
                for p in self.state.borrow().panes.values() {
                    let over = target.as_ref().filter(|(s, _)| s.pane == p.surface.pane && s.pane != source);
                    let dir = over.map(|(s, (x, y, _, _))| s.direction(at.0 - f64::from(*x), at.1 - f64::from(*y)));
                    p.surface.set_drop(dir);
                }
            }
            Drag::Scrollbar { pane, from_y, from_top } => {
                let (pane, from_y, from_top) = (*pane, *from_y, *from_top);
                drop(drag);
                if let Some(surface) = self.surface(pane)
                    && let Some((_, total, shown)) = surface.scrollbar()
                {
                    let track = f64::from(surface.rect().3.max(1));
                    let rows = (at.1 - from_y) / track * total as f64;
                    let top = (from_top + rows).clamp(0.0, total.saturating_sub(shown) as f64);
                    surface.scroll_to_row(top);
                }
            }
        }
        true
    }

    /// Puts tmux window `id` at `position` among the tabs: tmux moves a
    /// window one place at a time (swap-window -d -t +1 or -1).
    fn place_window(self: &Rc<Self>, id: u32, position: usize) {
        let windows = self.state.borrow().session.windows();
        let Some(from) = windows.iter().position(|w| w.id == id) else { return };
        self.command(Command::SelectWindow(windows[from].index));
        let step = if position > from { 1 } else { -1 };
        for _ in 0..position.abs_diff(from) {
            self.command(Command::SwapWindow(step));
        }
    }

    fn mouse_button(self: &Rc<Self>, state: ElementState, button: MouseButton) {
        let Some(at) = self.pointer.get() else { return };
        let mods = mouse_mods(self.mods.get());
        let pane_button = match button {
            MouseButton::Left => Some(Button::Left),
            MouseButton::Middle => Some(Button::Middle),
            MouseButton::Right => Some(Button::Right),
            _ => None,
        };
        if state == ElementState::Released {
            if button == MouseButton::Left && self.drag_released(at) {
                // The pointer shows again what is under it.
                self.pointer_moved(at);
                return;
            }
            if let (Some(pane), Some(b)) = (self.grab.get(), pane_button) {
                if let Some(surface) = self.surface(pane) {
                    let (x, y, _, _) = surface.rect();
                    surface.button_released(b, at.0 - f64::from(x), at.1 - f64::from(y), mods);
                }
                self.grab.set(None);
            }
            self.dirty.set(true);
            return;
        }
        if self.modal.borrow().is_some() {
            self.modal_click(at, button);
            return;
        }
        if button == MouseButton::Left
            && let Some(divider) = self.divider_at(at)
        {
            *self.drag.borrow_mut() = Some(Drag::Divider(divider));
            return;
        }
        let hit = self.ui.borrow().hit_at(at.0, at.1);
        let windows = || self.state.borrow().session.windows();
        match (hit, button) {
            (Some(Hit::Tab(i) | Hit::TabClose(i)), MouseButton::Middle) => {
                if let Some(info) = windows().get(i) {
                    self.close_tab(info.id);
                }
                return;
            }
            (Some(Hit::TabClose(i)), MouseButton::Left) => {
                if let Some(info) = windows().get(i) {
                    self.close_tab(info.id);
                }
                return;
            }
            (Some(Hit::Tab(i)), MouseButton::Left) => {
                if let Some(info) = windows().get(i) {
                    self.command(Command::SelectWindow(info.index));
                    *self.drag.borrow_mut() = Some(Drag::Tab { id: info.id, from: at, dragging: false, out: false });
                }
                return;
            }
            (Some(Hit::Tab(i)), MouseButton::Right) => {
                if let Some(info) = windows().get(i) {
                    self.tab_menu(info.id, at);
                }
                return;
            }
            (Some(Hit::TabBar), _) => return,
            (Some(Hit::SearchEntry(pane)), MouseButton::Left) => {
                if let Some(surface) = self.surface(pane) {
                    self.handle(Event::Focused { pane });
                    surface.focus_search(true);
                }
                return;
            }
            (Some(Hit::SearchUp(pane)), MouseButton::Left) => {
                if let Some(surface) = self.surface(pane) {
                    surface.navigate_search(true);
                }
                return;
            }
            (Some(Hit::SearchDown(pane)), MouseButton::Left) => {
                if let Some(surface) = self.surface(pane) {
                    surface.navigate_search(false);
                }
                return;
            }
            (Some(Hit::SearchClose(pane)), MouseButton::Left) => {
                if let Some(surface) = self.surface(pane) {
                    surface.end_search();
                }
                return;
            }
            (Some(Hit::BannerClose(pane)), MouseButton::Left) => {
                if let Some(surface) = self.surface(pane) {
                    surface.close_exited();
                }
                return;
            }
            (Some(Hit::DragHandle(pane)), MouseButton::Left) => {
                *self.drag.borrow_mut() = Some(Drag::Pane { pane, from: at, dragging: false });
                return;
            }
            (Some(Hit::Scrollbar(pane)), MouseButton::Left) => {
                if let Some(surface) = self.surface(pane)
                    && let Some((top, _, _)) = surface.scrollbar()
                {
                    *self.drag.borrow_mut() = Some(Drag::Scrollbar { pane, from_y: at.1, from_top: top as f64 });
                    surface.sync_scrollbar();
                    return;
                }
            }
            _ => {}
        }
        if let (Some((surface, (x, y, _, _))), Some(b)) = (self.pane_at(at), pane_button) {
            self.grab.set(Some(surface.pane));
            surface.button_pressed(b, at.0 - f64::from(x), at.1 - f64::from(y), mods);
        }
    }

    /// Ends the drag in progress at `at`; false when there is none.
    fn drag_released(self: &Rc<Self>, at: (f64, f64)) -> bool {
        let Some(drag) = self.drag.borrow_mut().take() else { return false };
        self.set_cursor(CursorIcon::Default);
        match drag {
            Drag::Tab { id, out: true, .. } => self.app.drop_tab(self, id),
            Drag::Pane { pane, dragging: true, .. } => {
                for p in self.state.borrow().panes.values() {
                    p.surface.set_drop(None);
                }
                if let Some((target, (x, y, _, _))) = self.pane_at(at).filter(|(s, _)| s.pane != pane) {
                    let dir = target.direction(at.0 - f64::from(x), at.1 - f64::from(y));
                    let effects = self.state.borrow_mut().session.move_pane(pane, target.pane, dir);
                    self.apply(effects);
                    self.queue_reconcile();
                }
            }
            _ => {}
        }
        self.dirty.set(true);
        true
    }

    /// A tab of another window dropped here, at the pointer's place among
    /// the tabs: that session's tmux window moves to this one.
    pub fn take_tab(self: &Rc<Self>, owner: &Rc<Window>, id: u32) {
        let count = self.state.borrow().session.windows().len();
        let position = match (self.pointer.get(), self.geometry.borrow().size.0) {
            (Some((x, _)), width) if width > 0 => ((x / (f64::from(width) / (count + 1) as f64)) as usize).min(count),
            _ => count,
        };
        let effects = owner.move_window(id, self, position);
        owner.apply(effects);
        owner.queue_reconcile();
        self.place_window(id, position);
        self.queue_reconcile();
        if let Some(window) = self.window() {
            window.focus_window();
        }
    }

    /// move-window of tmux window `id` from this window's session to the
    /// session of `dst`, at `position`; a session that ended in `dst`
    /// gives way to a new one. Returns this session's effects.
    fn move_window(self: &Rc<Self>, id: u32, dst: &Rc<Window>, position: usize) -> Vec<Effect> {
        let effects = {
            let mut st = self.state.borrow_mut();
            if !dst.session_ended.get() {
                st.session.move_window(id, &mut dst.state.borrow_mut().session, position)
            } else if let Some((session, effects)) = st.session.move_window_new(id) {
                dst.session_ended.set(false);
                dst.state.borrow_mut().session = session;
                effects
            } else {
                Vec::new()
            }
        };
        self.hand_over(id, dst);
        effects
    }

    /// ghostty's tabViewCreateWindow for a tab dropped outside every
    /// window: its tmux window moves to a new session in a new window.
    pub fn tab_to_new_window(self: &Rc<Self>, id: u32) {
        let Some((session, effects)) = self.state.borrow_mut().session.move_window_new(id) else { return };
        let window = self.app.add_window(session);
        self.hand_over(id, &window);
        self.apply(effects);
        self.queue_reconcile();
        window.queue_reconcile();
    }

    /// Gives the panes of tmux window `id` to `dst`, whose session has the
    /// window now: their events go to `dst` from now on.
    fn hand_over(&self, id: u32, dst: &Rc<Window>) {
        let mut surfaces = Vec::new();
        {
            let mut st = self.state.borrow_mut();
            let mut to = dst.state.borrow_mut();
            let windows = to.session.windows();
            for pane in windows.into_iter().filter(|w| w.id == id).flat_map(|w| w.panes).map(|p| p.pane) {
                let Some(p) = st.panes.remove(&pane) else { continue };
                surfaces.push(p.surface.clone());
                to.panes.insert(pane, p);
                self.app.set_owner(pane, dst);
            }
        }
        // A prompt answered by keys belongs to the client it was opened in.
        for surface in surfaces {
            surface.set_copy_prompt(None);
            surface.set_focused(false);
        }
        self.ratios.borrow_mut().remove(&id);
    }

    fn modal_click(self: &Rc<Self>, at: (f64, f64), button: MouseButton) {
        let hit = self.modal_ui.borrow().as_ref().and_then(|c| c.hit_at(at.0, at.1));
        let is_menu = matches!(&*self.modal.borrow(), Some(Modal::Menu(_)));
        let is_list = matches!(&*self.modal.borrow(), Some(Modal::List(_)));
        match hit {
            None if is_menu || is_list => self.close_modal(),
            None => {}
            Some(Hit::Row(i)) if button == MouseButton::Left => match &*self.modal.borrow() {
                Some(Modal::Menu(menu)) if menu.items[i].0.enabled => {
                    let (action, tab) = (menu.items[i].1, menu.tab);
                    let weak = Rc::downgrade(self);
                    mainloop::idle_once(move || {
                        if let Some(win) = weak.upgrade() {
                            win.menu_chosen(action, tab);
                        }
                    });
                }
                Some(Modal::List(list)) => {
                    let index = list.shown[i];
                    let weak = Rc::downgrade(self);
                    mainloop::idle_once(move || {
                        if let Some(win) = weak.upgrade() {
                            win.list_chosen(index);
                        }
                    });
                }
                _ => {}
            },
            Some(Hit::Button(i)) if button == MouseButton::Left => {
                let response = match &*self.modal.borrow() {
                    Some(Modal::Dialog(d)) => d.responses.get(i).copied(),
                    _ => None,
                };
                if let Some(response) = response {
                    self.respond(response);
                }
            }
            Some(_) => {}
        }
        self.dirty.set(true);
    }

    fn wheel(self: &Rc<Self>, delta: MouseScrollDelta) {
        let Some(at) = self.pointer.get() else { return };
        let scale = self.geometry.borrow().scale;
        // GTK's deltas: detents of a wheel, a touchpad's logical pixels, both
        // positive down and right.
        let (dx, dy, precision) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (-f64::from(x), -f64::from(y), false),
            MouseScrollDelta::PixelDelta(PhysicalPosition { x, y }) => (-x / scale, -y / scale, true),
        };
        if let Some(Modal::List(list)) = &mut *self.modal.borrow_mut() {
            let rows = if precision { dy / 20.0 } else { dy };
            let max = list.shown.len().saturating_sub(list.fit);
            list.scroll = (list.scroll as f64 + rows).round().clamp(0.0, max as f64) as usize;
            self.dirty.set(true);
            return;
        }
        if self.modal.borrow().is_some() {
            return;
        }
        if self.ui.borrow().hit_at(at.0, at.1).is_some_and(|h| matches!(h, Hit::Tab(_) | Hit::TabClose(_) | Hit::TabBar)) {
            // libadwaita's tab bar: the wheel scrolls the tabs that do not
            // fit, which the next frame keeps in range.
            let (first, followed) = self.tab_scroll.get();
            let overflows = self.tab_ranges.borrow().len() < self.state.borrow().session.windows().len();
            if overflows && dy != 0.0 {
                let first = if dy > 0.0 { first + 1 } else { first.saturating_sub(1) };
                self.tab_scroll.set((first, followed));
                self.dirty.set(true);
            }
            return;
        }
        let Some((surface, _)) = self.pane_at(at) else { return };
        let mods = mouse_mods(self.mods.get());
        if dy != 0.0 {
            surface.wheel(dy, precision, mods);
        }
        if dx != 0.0 {
            surface.horizontal_scroll(dx, precision, mods);
        }
    }

    /// Before winit waits: the window asks to be drawn when something shown
    /// changed, and the input method follows the cursor.
    pub fn sync(self: &Rc<Self>) -> Option<Instant> {
        let window = self.window()?;
        let shown: HashSet<PaneId> = self.geometry.borrow().panes.iter().map(|(id, _)| *id).collect();
        let mut redraw = self.dirty.replace(false);
        let mut next: Option<Instant> = None;
        let now = Instant::now();
        for (id, p) in self.state.borrow().panes.iter() {
            let needs = p.surface.take_needs_draw();
            if shown.contains(id) {
                redraw |= needs;
                if let Some(at) = p.surface.next_change() {
                    if at <= now {
                        redraw = true;
                    } else {
                        next = Some(next.map_or(at, |n| n.min(at)));
                    }
                }
            }
        }
        let expired = {
            let mut toasts = self.toasts.borrow_mut();
            let before = toasts.len();
            toasts.retain(|(_, until)| *until > now);
            if let Some(until) = toasts.iter().map(|(_, u)| *u).min() {
                next = Some(next.map_or(until, |n| n.min(until)));
            }
            before != toasts.len()
        };
        redraw |= expired;
        if self.transitioning() {
            self.relayout();
            redraw = true;
        }
        if redraw {
            window.request_redraw();
        }
        if let Some(surface) = self.active_surface()
            && let Some(area) = surface.ime_area()
            && self.ime_area.replace(Some(area)) != Some(area)
        {
            let (x, y, w, h) = area;
            window.set_ime_cursor_area(PhysicalPosition::new(x, y), PhysicalSize::new(w, h));
        }
        next
    }

    /// Draws the window: the background, the panes of the current tab, the
    /// interface over them, and the open box over that.
    fn draw(self: &Rc<Self>) {
        let Ok(gpu) = self.app.gpu() else { return };
        let config = self.app.config();
        let colors = Colors::new(&config);
        let panes: Vec<Rc<Surface>> = {
            let g = self.geometry.borrow();
            let st = self.state.borrow();
            g.panes.iter().filter_map(|(id, _)| st.panes.get(id).map(|p| p.surface.clone())).collect()
        };
        let canvas = self.interface(&colors);
        let modal = self.modal_interface(&colors);
        let mut os = self.os.borrow_mut();
        let Some(os) = os.as_mut() else { return };
        let size = os.window.inner_size();
        let Some(mut target) = os.surface.frame(&gpu) else { return };
        let format = os.surface.format();
        let viewport = (0, 0, size.width, size.height);
        let mut background = Frame::new(surface::background(&config), surface::opacity(&config));
        os.ui.draw(&gpu, &mut target, &mut background, viewport, true);
        for surface in &panes {
            surface.render(&gpu, format, &mut target);
        }
        let mut canvas = canvas;
        os.ui.draw(&gpu, &mut target, &mut canvas.under, viewport, false);
        os.ui.draw(&gpu, &mut target, &mut canvas.frame, viewport, false);
        *self.ui.borrow_mut() = canvas;
        if let Some(mut modal) = modal {
            os.modal.draw(&gpu, &mut target, &mut modal.frame, viewport, false);
            *self.modal_ui.borrow_mut() = Some(modal);
        }
        #[cfg(test)]
        self.keep_shown(&gpu, &target, os.surface.config());
        // Wayland's frame callback paces the next frame.
        os.window.pre_present_notify();
        target.present(&gpu);
    }

    /// Counts the frame drawn into `target`, and reads back the bright
    /// pixels of each pane's rectangle where the surface allows it.
    #[cfg(test)]
    fn keep_shown(&self, gpu: &render::Gpu, target: &render::Target, config: &wgpu::SurfaceConfiguration) {
        let mut shown = self.shown.borrow_mut();
        shown.frames += 1;
        shown.bright.clear();
        if !config.usage.contains(wgpu::TextureUsages::COPY_SRC) {
            return;
        }
        let pixels = target.pixels(gpu);
        let (width, height) = target.size();
        for &(pane, (x, y, w, h)) in &self.geometry.borrow().panes {
            let (x0, y0) = ((x.max(0) as u32).min(width), (y.max(0) as u32).min(height));
            let (x1, y1) = ((x0 + w).min(width), (y0 + h).min(height));
            let rows = (y0..y1).map(|row| (row * width) as usize * 4);
            let rect = rows.flat_map(|at| pixels[at + x0 as usize * 4..at + x1 as usize * 4].chunks_exact(4));
            let bright = rect.filter(|px| px[..3].iter().any(|&c| c > 150)).count();
            shown.bright.insert(pane, bright);
        }
    }

    /// The interface over the panes: the dividers, the tab bar, what ghostty
    /// shows over each pane, and the toast.
    fn interface(&self, colors: &Colors) -> Canvas {
        let g = self.geometry.borrow();
        let mut c = Canvas::new(self.app.ui_cell(g.scale));
        for d in &g.dividers {
            let (x, y, w, h) = d.rect;
            c.under.rects.push(render::frame::Rect { x, y, w, h, color: colors.divider });
        }
        let st = self.state.borrow();
        for (pane, rect) in &g.panes {
            let Some(p) = st.panes.get(pane) else { continue };
            let overlays = p.surface.overlays();
            let search = p.surface.search.borrow();
            let focused = p.surface.search_focused() && p.surface.focused.get();
            let search = overlays.search.then(|| (&search.entry, search.count.as_str(), focused));
            ui::pane_overlays(&mut c, *pane, *rect, &overlays, search, colors);
        }
        if g.tab_bar > 0 {
            let attention = self.attention.borrow();
            let tabs: Vec<TabLabel> = st
                .session
                .windows()
                .iter()
                .map(|info| {
                    TabLabel { title: self.tab_title_in(&st, info), active: info.active, attention: attention.contains(&info.id) }
                })
                .collect();
            let shown = ui::tab_slots((g.size.0 / c.cell.0.max(1)) as u16, tabs.len());
            let active = st.session.windows().iter().position(|w| w.active).unwrap_or(0);
            let active_id = st.session.windows().get(active).map(|w| w.id);
            let (mut first, followed) = self.tab_scroll.get();
            // libadwaita scrolls a tab into view when it is selected.
            if followed != active_id {
                first = first.min(active).max((active + 1).saturating_sub(shown));
            }
            first = first.min(tabs.len().saturating_sub(shown));
            self.tab_scroll.set((first, active_id));
            let bottom = self.app.config().tab_bar_position == TabBarPosition::Bottom;
            *self.tab_ranges.borrow_mut() = ui::tab_bar(&mut c, g.tab_bar_y, g.size.0, bottom, &tabs, first, colors);
        }
        if let Some((text, _)) = self.toasts.borrow().last() {
            ui::toast(&mut c, g.size, text, colors);
        }
        c
    }

    /// `tab_title` with the state already borrowed.
    fn tab_title_in(&self, st: &State, info: &mux::WindowInfo) -> String {
        let active = info.panes.iter().find(|p| p.active).and_then(|p| st.panes.get(&p.pane));
        let title = Some(info.name.as_str())
            .filter(|n| info.renamed && !n.is_empty())
            .or_else(|| active.and_then(|p| p.title_override.as_deref()))
            .or_else(|| active.map(|p| p.title.as_str()).filter(|t| !t.is_empty()))
            .unwrap_or("tapust");
        let mut shown = String::new();
        if active.is_some_and(|p| p.surface.bell_ringing()) {
            shown.push_str("\u{1F514} ");
        }
        if info.zoomed {
            shown.push_str("\u{1F50D} ");
        }
        shown + title
    }

    /// The open dialog, list or menu.
    fn modal_interface(&self, colors: &Colors) -> Option<Canvas> {
        let mut modal = self.modal.borrow_mut();
        let modal = modal.as_mut()?;
        let g = self.geometry.borrow();
        let mut c = Canvas::new(self.app.ui_cell(g.scale));
        match modal {
            Modal::Dialog(d) => {
                let view = DialogView {
                    heading: &d.heading,
                    body: &d.body,
                    text: d.text.as_ref().map(|(t, s)| (t.as_str(), *s)),
                    entry: d.entry.as_ref(),
                    buttons: &d.buttons,
                    focus: if d.entry.is_some() { d.buttons.len() - 1 } else { d.focus },
                };
                d.text_max = ui::dialog(&mut c, g.size, &view, colors);
            }
            Modal::List(list) => {
                // The profile list shows each profile's icon, where there are any.
                let size = ui::list_icon_size(c.cell);
                let icons: Vec<_> = match list.kind {
                    ListKind::Profiles(_) => list.profiles.iter().map(|p| crate::icon::of(p, size)).collect(),
                    _ => Vec::new(),
                };
                let rows: Vec<Row> = list
                    .shown
                    .iter()
                    .map(|&i| {
                        let e = &list.entries[i];
                        let subtitle = if e.action.is_empty() { e.description.clone() } else { e.action.clone() };
                        let icon = match e.run {
                            Run::ChooseProfile(p) => icons.get(p).cloned().flatten(),
                            _ => None,
                        };
                        Row { title: e.title.clone(), subtitle, accel: e.accel.clone(), emphasized: list.bold == Some(i), icon }
                    })
                    .collect();
                let placeholder = match list.kind {
                    ListKind::Palette(_) => "Execute a command\u{2026}",
                    ListKind::TabOverview => "Search tabs\u{2026}",
                    ListKind::Profiles(_) => "Choose a profile\u{2026}",
                };
                let view = ui::ListView {
                    entry: &list.query,
                    placeholder,
                    rows: &rows,
                    selected: Some(list.selected),
                    scroll: list.scroll,
                    icons: icons.iter().any(Option::is_some),
                };
                list.fit = ui::list(&mut c, g.size, &view, colors);
                keep_in_view(list);
            }
            Modal::Menu(menu) => {
                let rows: Vec<MenuRow> = menu
                    .items
                    .iter()
                    .map(|(r, _)| MenuRow { label: r.label.clone(), enabled: r.enabled, checked: r.checked, separated: r.separated })
                    .collect();
                ui::menu(&mut c, g.size, menu.at, &rows, menu.selected, colors);
            }
        }
        Some(c)
    }
}

/// Scrolls a list so its selected row shows.
fn keep_in_view(list: &mut List) {
    let fit = list.fit.max(1);
    if list.selected < list.scroll {
        list.scroll = list.selected;
    } else if list.selected >= list.scroll + fit {
        list.scroll = list.selected + 1 - fit;
    }
}

/// ghostty's input/paste encode (after xterm): bytes that could inject
/// commands become spaces, a bracketed paste is fenced, and an unbracketed
/// one sends line feeds as carriage returns.
fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    const STRIP: [u8; 16] = [0x00, 0x08, 0x05, 0x04, 0x1B, 0x7F, 0x03, 0x1C, 0x15, 0x1A, 0x11, 0x13, 0x17, 0x16, 0x12, 0x0F];
    let mut bytes: Vec<u8> = text.bytes().map(|b| if STRIP.contains(&b) { b' ' } else { b }).collect();
    if bracketed {
        bytes.splice(0..0, *b"\x1b[200~");
        bytes.extend_from_slice(b"\x1b[201~");
    } else {
        for b in &mut bytes {
            if *b == b'\n' {
                *b = b'\r';
            }
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_encoding_follows_ghostty() {
        assert_eq!(encode_paste("a\nb\x1bc\x03", false), b"a\rb c ");
        assert_eq!(encode_paste("a\nb", true), b"\x1b[200~a\nb\x1b[201~");
    }

    /// A pane in a split keeps at least its smallest size, whatever the ratio.
    #[test]
    fn splits_give_each_side_its_ratio_within_the_smallest_sizes() {
        let tree = Node::Split(Box::new(mux::Split { horizontal: true, ratio: 0.5, first: Node::Leaf(1), second: Node::Leaf(2) }));
        let mut g = Geometry::default();
        place(&tree, (0, 0, 101, 50), &[0.5], &mut 0, &mut Vec::new(), &|_| (10, 10), &mut g);
        assert_eq!(g.panes, [(1, (0, 0, 50, 50)), (2, (51, 0, 50, 50))]);
        assert_eq!(g.dividers[0].rect, (50, 0, 1, 50));
        let mut g = Geometry::default();
        place(&tree, (0, 0, 101, 50), &[0.95], &mut 0, &mut Vec::new(), &|_| (10, 10), &mut g);
        assert_eq!(g.panes[1].1, (91, 0, 10, 50));
        assert_eq!(g.ancestors[&2], [(0, true)]);
    }

    #[test]
    fn a_press_of_the_held_key_repeats_it() {
        use winit::keyboard::KeyCode;
        let (l, b) = (PhysicalKey::Code(KeyCode::KeyL), PhysicalKey::Code(KeyCode::KeyB));
        let held = HeldKey::default();
        assert!(!held.pressed(l, false));
        // Pressed again without a release, as a compositor's repeat.
        assert!(held.pressed(l, false));
        held.released(b);
        assert!(held.pressed(l, false), "another key's release leaves it held");
        held.released(l);
        assert!(!held.pressed(l, false));
        assert!(!held.pressed(b, false), "another key is a press");
        assert!(held.pressed(b, true), "winit's mark is a repeat");
        held.clear();
        assert!(!held.pressed(b, false), "the focus lost lets it go");
    }

    /// Tests of moving panes, which run tapust's windows in a display: a
    /// headless sway on Linux, the desktop of the signed-in user on Windows.
    #[cfg(any(target_os = "linux", windows))]
    mod display {
        use super::*;
        use crate::handoff::tests::Tmux;
        use crate::headless::{self, Tapust};

        #[test]
        #[cfg_attr(not(feature = "external-tests"), ignore = "runs a display and a shell")]
        fn a_pane_is_handed_over_to_another_process() {
            headless::run("window::tests::display::pane_handed_over_in_a_display");
        }

        #[test]
        #[ignore = "run in a display by a_pane_is_handed_over_to_another_process"]
        fn pane_handed_over_in_a_display() {
            use crate::control::client;

            let mut tapust = Tapust::start(COMMAND, None);
            let win = first_window(&tapust);
            win.command(split());
            tapust.wait_until("the split shown", || placed(&win).len() == 2);
            let pids = || {
                let st = win.state.borrow();
                let mut pids: Vec<u32> = st.panes.values().filter_map(|p| Some(p.io.as_ref()?.pty.pid())).collect();
                pids.sort();
                pids
            };
            tapust.wait_until("both programs", || pids().len() == 2);
            let (given, kept) = (pids()[0], pids()[1]);
            let shows = |pid: u32, text: &str| {
                let st = win.state.borrow();
                let io = st.panes.values().find_map(|p| p.io.as_ref().filter(|io| io.pty.pid() == pid));
                io.is_some_and(|io| io.shared.term.lock().replay().windows(text.len()).any(|w| w == text.as_bytes()))
            };
            let text = "line 30 of the pane";
            tapust.wait_until("the programs' output", || shows(given, text) && shows(kept, text));
            let socket = crate::control::path().expect("the control socket").to_owned();

            // A process that does not take the pane leaves it going on.
            let asking = socket.clone();
            let taker = std::thread::spawn(move || {
                let listed = client::panes(&asking).unwrap();
                drop(client::take(&asking, given).unwrap());
                listed
            });
            tapust.wait_until("the pane not taken", || taker.is_finished());
            let mut listed: Vec<u32> = taker.join().unwrap().iter().map(|p| p.pid).collect();
            listed.sort();
            assert_eq!(listed, [given, kept]);
            let typed = || {
                let st = win.state.borrow();
                let p = st.panes.values().find(|p| p.io.as_ref().is_some_and(|io| io.pty.pid() == given));
                p.and_then(|p| p.io.as_ref()).expect("the pane").shared.write(b"typed");
            };
            typed();
            tapust.wait_until("the pane going on", || shows(given, "typed"));

            // One that takes it goes on with the program, and the pane goes.
            let taker = std::thread::spawn(move || {
                let (handoff, taking) = client::take(&socket, given).unwrap();
                let shown = handoff.replay.windows(text.len()).any(|w| w == text.as_bytes());
                let mut pty = crate::pty::Pty::adopt(handoff.master).expect("the program still runs");
                taking.confirm().unwrap().started();
                pty.hold();
                (shown, pty)
            });
            tapust.wait_until("the pane taken", || taker.is_finished());
            let (shown, pty) = taker.join().unwrap();
            assert!(shown, "the pane's screen comes along");
            tapust.wait_until("the pane gone", || pids() == [kept]);
            assert_eq!(placed(&win).len(), 1);
            assert_eq!(pty.pid(), given);
        }

        /// tmux runs in a pane as if it had been started there, and the
        /// pane's program goes on in its session, from where tapust back
        /// takes it back into the pane that shows tmux. Detached in the pane,
        /// tmux leaves it, and the pane closes while the program goes on in
        /// tmux, from where tapust back takes it into a new tab. tmux that
        /// ends before it takes the program gives it back.
        #[test]
        #[cfg_attr(not(feature = "external-tests"), ignore = "runs a display, tmux and a shell")]
        fn a_pane_moves_into_tmux() {
            headless::run("window::tests::display::pane_moved_into_tmux_in_a_display");
        }

        #[test]
        #[ignore = "run in a display by a_pane_moves_into_tmux"]
        fn pane_moved_into_tmux_in_a_display() {
            use std::sync::atomic::Ordering;

            use crate::handoff::tests::{END, RELAY, RELAY_BY_TEST};

            let tmux = tmux();
            let mut tapust = Tapust::start(ECHOING, None);
            let win = first_window(&tapust);
            let first = tab_panes(&win)[0];
            let io_of = |pane: PaneId, f: &dyn Fn(&PaneIo<term::Terminal>) -> bool| {
                let st = win.state.borrow();
                st.panes.get(&pane).and_then(|p| p.io.as_ref()).is_some_and(f)
            };
            let runs = |pane: PaneId, pid: u32| io_of(pane, &|io| io.pty.pid() == pid);
            let shows = |pane: PaneId, text: &str| {
                io_of(pane, &|io| io.shared.term.lock().replay().windows(text.len()).any(|w| w == text.as_bytes()))
            };
            let type_in = |pane: PaneId, text: &[u8]| assert!(io_of(pane, &|io| { io.shared.write(text); true }), "no pane to type in");
            let running = |pid: u32| {
                let st = win.state.borrow();
                st.panes.iter().find(|(_, p)| p.io.as_ref().is_some_and(|io| io.pty.pid() == pid)).map(|(&pane, _)| pane)
            };
            let tabs = || win.state.borrow().session.windows().len();
            tapust.wait_until("the program's output", || shows(first, "line 30 of the pane"));
            let pid = win.state.borrow().panes[&first].io.as_ref().expect("the program").pty.pid();
            // A second pane keeps the window when the first closes.
            win.command(split());
            // As `tapust take PID` and `tapust back PID` ask from outside tapust.
            let ask = |tapust: &mut Tapust, back: bool| {
                let asking = std::thread::spawn(move || {
                    if back { crate::handoff::back(Some(pid)) } else { crate::handoff::take(Some(pid)) }
                });
                tapust.wait_until("the end of the move", || asking.is_finished());
                asking.join().unwrap()
            };

            // tmux that ends before it takes the program gives it back.
            RELAY_BY_TEST.store(END, Ordering::Relaxed);
            let ended = ask(&mut tapust, false);
            assert!(ended.as_ref().is_err_and(|err| err.starts_with("tmux ended")), "{ended:?}");
            assert!(runs(first, pid));
            type_in(first, b"back\r");
            tapust.wait_until("the program back", || shows(first, &format!("got back {pid}")));

            // tmux that runs the relay takes it with its screen, and the pane
            // shows tmux, where what is typed goes to the program.
            RELAY_BY_TEST.store(RELAY, Ordering::Relaxed);
            assert_eq!(ask(&mut tapust, false), Ok(()));
            assert!(!runs(first, pid), "the pane runs the tmux client");
            tapust.wait_until("the screen in tmux", || tmux.screen().contains("line 30 of the pane"));
            type_in(first, b"on\r");
            tapust.wait_until("the program in tmux", || tmux.screen().contains(&format!("got on {pid}")));
            tapust.wait_until("tmux in the pane", || shows(first, &format!("got on {pid}")));

            // tapust back takes it back into the pane, which shows tmux, and
            // the session ends with the relay.
            assert_eq!(ask(&mut tapust, true), Ok(()));
            assert!(runs(first, pid), "the program back in its pane");
            type_in(first, b"home\r");
            tapust.wait_until("the program in the pane", || shows(first, &format!("got home {pid}")));
            tapust.wait_until("the session gone", || !tmux.run(&["has-session"]));
            let records = || {
                let st = win.state.borrow();
                st.away.len() + st.moved.len() + st.coming.len()
            };
            assert_eq!(records(), 0, "a record of the program back");

            // Detached in the pane, tmux leaves it, and the pane closes,
            // while the program goes on in tmux.
            assert_eq!(ask(&mut tapust, false), Ok(()));
            tapust.wait_until("tmux in the pane", || shows(first, &format!("got home {pid}")) && !runs(first, pid));
            #[cfg(target_os = "linux")]
            type_in(first, b"\x02d");
            // The server tapust starts in WSL reads the user's configuration,
            // whose prefix may be another key.
            #[cfg(windows)]
            assert!(tmux.run(&["detach-client"]), "tmux detached the pane");
            tapust.wait_until("the pane closed", || !win.state.borrow().panes.contains_key(&first));
            assert_eq!(running(pid), None);
            assert_eq!(records(), 0, "a record of the program after its pane closed");
            assert!(tmux.run(&["send-keys", "away", "Enter"]), "the session there");
            tapust.wait_until("the program in tmux", || tmux.screen().contains(&format!("got away {pid}")));

            // tapust back takes it into a new tab, and the session ends.
            let before = tabs();
            assert_eq!(ask(&mut tapust, true), Ok(()));
            let tab = running(pid).expect("the program in a pane");
            assert_eq!(tabs(), before + 1, "a new tab");
            assert_eq!(tab_panes(&win), [tab], "the program in the new tab");
            type_in(tab, b"tab\r");
            tapust.wait_until("the program in the new tab", || shows(tab, &format!("got tab {pid}")));
            tapust.wait_until("the session gone", || !tmux.run(&["has-session"]));
            assert_eq!(records(), 0, "a record of the program in the new tab");
        }

        /// What every pane runs: 30 lines of text, then nothing while the
        /// test runs but the echo of what is typed. On Windows, where only a
        /// program that reads the console has what is typed echoed, it reads
        /// lines.
        #[cfg(target_os = "linux")]
        pub(super) const COMMAND: &str = "printf 'line %s of the pane\\n' $(seq 30); exec sleep 60";
        #[cfg(windows)]
        pub(super) const COMMAND: &str = ECHOING;

        /// 30 lines of text, then `got LINE PID` for each line it reads, with
        /// its own pid.
        #[cfg(target_os = "linux")]
        const ECHOING: &str = "printf 'line %s of the pane\\n' $(seq 30); while read x; do echo \"got $x $$\"; done";
        #[cfg(windows)]
        const ECHOING: &str = r#"powershell.exe -NoLogo -NoProfile -Command "1..30 | % { 'line ' + $_ + ' of the pane' }; while ($true) { $x = Read-Host; 'got ' + $x + ' ' + $PID }""#;

        /// The server of tmux that a tmux run without -S finds: on Linux, one
        /// of the test's own, which reads no configuration and stays without
        /// sessions.
        #[cfg(target_os = "linux")]
        fn tmux() -> Tmux {
            use std::os::unix::fs::DirBuilderExt;
            let tmpdir = PathBuf::from(std::env::var_os("TMUX_TMPDIR").expect("the tests' tmux directory"));
            let base = tmpdir.join(format!("tmux-{}", unsafe { libc::getuid() }));
            std::fs::DirBuilder::new().mode(0o700).create(&base).expect("tmux's directory");
            Tmux::server(base.join("default"))
        }

        /// The server of tmux in WSL that a tmux run without -S finds, which
        /// tapust starts and which ends with its last session, as tapust has
        /// it: one of the test's own would end there too.
        #[cfg(windows)]
        fn tmux() -> Tmux {
            use std::os::windows::process::CommandExt;
            let wsl = |args: &[&str]| {
                let mut command = std::process::Command::new("wsl.exe");
                command.arg("-e").args(args).creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
                command.output().expect("wsl.exe runs")
            };
            let tmpdir = std::env::var("TMUX_TMPDIR").expect("the tests' tmux directory");
            let base = format!("{tmpdir}/tmux-{}", String::from_utf8_lossy(&wsl(&["id", "-u"]).stdout).trim());
            assert!(wsl(&["mkdir", "-p", "-m", "700", &base]).status.success(), "tmux's directory");
            Tmux::at(PathBuf::from(format!("{base}/default")))
        }

        pub(super) fn first_window(tapust: &Tapust) -> Rc<Window> {
            tapust.app().windows()[0].clone()
        }

        pub(super) fn split() -> Command {
            Command::SplitWindow { horizontal: true, before: false, full: false, cwd_of_active: true }
        }

        /// The panes of the window's current tab.
        pub(super) fn tab_panes(win: &Window) -> Vec<PaneId> {
            let st = win.state.borrow();
            let mut panes = Vec::new();
            st.session.tree(st.session.current()).expect("the current tab").0.leaves(&mut panes);
            panes
        }

        /// The panes the window lays out.
        pub(super) fn placed(win: &Window) -> Vec<PaneId> {
            win.geometry.borrow().panes.iter().map(|(id, _)| *id).collect()
        }
    }

    /// A key held down repeats its `-r` binding past the repeat time, also
    /// when its repeats come as presses without a release (a compositor or
    /// an input method repeating keys itself, which winit does not mark),
    /// as in the GTK version: prefix and L held move the divider each time.
    /// Tests that run tapust in a headless sway, which only Linux has.
    #[cfg(target_os = "linux")]
    mod sway {
        use super::display::{COMMAND, first_window, placed, split, tab_panes};
        use super::*;
        use crate::headless::{self, Tapust};

        #[test]
        #[cfg_attr(not(feature = "external-tests"), ignore = "runs sway and /bin/sh")]
        fn a_held_key_repeats_its_binding() {
            headless::run("window::tests::sway::held_key_in_sway");
        }

        #[test]
        #[ignore = "run in a headless sway by a_held_key_repeats_its_binding"]
        fn held_key_in_sway() {
            use winit::keyboard::{KeyCode, KeyLocation};
            let mut tapust = Tapust::start(COMMAND, None);
            let win = first_window(&tapust);
            win.command(split());
            tapust.wait_until("the split shown", || placed(&win).len() == 2);
            let pane = win.state.borrow().session.active_pane();
            let divider = || win.geometry.borrow().dividers[0].rect.0;
            // A press as the keyboard handler makes it, through the held key.
            let press = |text: &str, code: KeyCode, mods: ModifiersState| {
                let press = Press {
                    key: Key::Character(text.into()),
                    code: Some(code),
                    location: KeyLocation::Standard,
                    mods,
                    consumed: mods & ModifiersState::SHIFT,
                    unshifted: text.to_lowercase().chars().next(),
                };
                let repeat = win.held_key.pressed(PhysicalKey::Code(code), false);
                win.key(pane, press, None, repeat);
            };
            press("b", KeyCode::KeyB, ModifiersState::CONTROL);
            win.held_key.released(PhysicalKey::Code(KeyCode::KeyB));
            // After the prefix keys are commands, which no input method takes.
            assert!(!win.ime_on.get(), "the input method is off after the prefix");
            let start = divider();
            press("L", KeyCode::KeyL, ModifiersState::SHIFT);
            tapust.wait_until("the first resize", || divider() != start);
            let step = divider() - start;
            assert!(step > 0, "prefix L moves the divider right");
            // Past tmux's repeat time, as a key's first repeat comes after its delay.
            std::thread::sleep(Duration::from_millis(700));
            for _ in 0..3 {
                press("L", KeyCode::KeyL, ModifiersState::SHIFT);
            }
            win.held_key.released(PhysicalKey::Code(KeyCode::KeyL));
            // Each resize moves the divider by the same cells, give or take a
            // pixel of rounding.
            tapust.wait_until("three more resizes", || (divider() - start - 4 * step).abs() <= 3);
            // The repeat time over, keys are text again.
            tapust.wait_until("the input method back on", || win.ime_on.get());
        }

        /// The pane's program printed COMMAND's last line.
        fn printed(win: &Window, pane: PaneId) -> bool {
            let st = win.state.borrow();
            let Some(io) = st.panes.get(&pane).and_then(|p| p.io.as_ref()) else { return false };
            let term = io.shared.term.lock();
            let y = term.cursor().y;
            y > 0 && term.row(y - 1).iter().filter_map(|c| c.char()).collect::<String>().starts_with("line 30 ")
        }

        /// A pane stays in copy mode while zooming, unzooming and splitting
        /// resize it. Resizing the copy mode redraws it, and the redraw's
        /// SelectionChanged reaches the window while it is resizing the pane.
        #[test]
        #[cfg_attr(not(feature = "external-tests"), ignore = "runs sway and /bin/sh")]
        fn a_pane_in_copy_mode_survives_resizes() {
            headless::run("window::tests::sway::copy_mode_resized_in_sway");
        }

        #[test]
        #[ignore = "run in a headless sway by a_pane_in_copy_mode_survives_resizes"]
        fn copy_mode_resized_in_sway() {
            let mut tapust = Tapust::start(COMMAND, None);
            let win = first_window(&tapust);
            let cols = |pane: PaneId| -> Option<u16> {
                let st = win.state.borrow();
                st.panes.get(&pane).and_then(|p| p.io.as_ref()).map(|io| io.shared.term.lock().cols())
            };
            win.command(split());
            let pane = win.state.borrow().session.active_pane();
            tapust.wait_until("the split's program", || cols(pane).is_some());
            win.command(Command::CopyMode { page_up: false });
            let surface = win.state.borrow().panes[&pane].surface.clone();
            assert!(surface.in_copy_mode());

            let mut width = cols(pane);
            for (what, command) in [("zoomed", Command::ZoomPane), ("unzoomed", Command::ZoomPane), ("split", split())] {
                win.command(command);
                tapust.wait_until(what, || cols(pane) != width);
                width = cols(pane);
                assert!(surface.in_copy_mode(), "{what}: the pane left copy mode");
            }
        }

        /// A layout's windows, tabs, splits and directories are restored: the
        /// application reports the layout it was given, first from the
        /// directories the panes start in and, once every tab was shown, from
        /// where their programs run.
        #[test]
        #[cfg_attr(not(feature = "external-tests"), ignore = "runs sway and /bin/sh")]
        fn a_layout_is_restored() {
            headless::run("window::tests::sway::layout_restored_in_sway");
        }

        #[test]
        #[ignore = "run in a headless sway by a_layout_is_restored"]
        fn layout_restored_in_sway() {
            use crate::layout::{Layout, Tree};

            let config_home = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("a configuration directory"));
            let dirs = config_home.parent().expect("the test's directory").join("dirs");
            let dir = |name: &str| {
                let dir = dirs.join(name);
                std::fs::create_dir_all(&dir).unwrap();
                Tree::Pane(Some(dir))
            };
            let split = |horizontal, ratio, first, second| Tree::Split {
                horizontal,
                ratio,
                first: Box::new(first),
                second: Box::new(second),
            };
            let layout = Layout {
                windows: vec![
                    vec![split(true, 0.25, dir("a"), split(false, 0.75, dir("b"), dir("c d"))), dir("e")],
                    vec![dir("f")],
                ],
            };
            let mut tapust = Tapust::start(COMMAND, Some(layout.clone()));
            let app = tapust.app();
            assert_eq!(app.layout(), layout);

            let windows = app.windows();
            assert_eq!(windows.len(), 2);
            for win in &windows {
                let tabs = win.state.borrow().session.windows();
                for tab in tabs {
                    win.command(Command::SelectWindow(tab.index));
                    let started = || {
                        let st = win.state.borrow();
                        tab.panes.iter().all(|p| st.panes.get(&p.pane).is_some_and(|pane| pane.io.is_some()))
                    };
                    tapust.wait_until("the tab's programs", started);
                }
            }
            tapust.wait_until("the programs in their directories", || app.layout() == layout);
        }

        /// previous_tab and next_tab select the tab before and after, wrapping
        /// around as ghostty's do, and the window shows it; with one tab they
        /// do nothing, so that a performable binding's key goes on.
        #[test]
        #[cfg_attr(not(feature = "external-tests"), ignore = "runs sway and /bin/sh")]
        fn previous_and_next_tab_wrap_around() {
            headless::run("window::tests::sway::tabs_switched_in_sway");
        }

        #[test]
        #[ignore = "run in a headless sway by previous_and_next_tab_wrap_around"]
        fn tabs_switched_in_sway() {
            let mut tapust = Tapust::start(COMMAND, None);
            let win = first_window(&tapust);
            let active = || win.state.borrow().session.active_pane();
            let tab = || win.state.borrow().session.windows().iter().position(|w| w.active);
            let first = active();
            assert!(!win.perform(first, Binding::Tab { next: true }));
            assert!(!win.perform(first, Binding::Tab { next: false }));

            let mut panes = vec![first];
            for _ in 2..=3 {
                win.command(Command::NewWindow { cwd_of_active: false, at: NewAt::AfterLast });
                let pane = active();
                tapust.wait_until("the new tab shown", || placed(&win) == [pane]);
                panes.push(pane);
            }
            assert_eq!(tab(), Some(2));
            for (next, position) in [(true, 0), (true, 1), (false, 0), (false, 2), (false, 1)] {
                assert!(win.perform(active(), Binding::Tab { next }));
                assert_eq!(tab(), Some(position), "next: {next}");
                let pane = panes[position];
                assert_eq!(active(), pane, "the session's window, next: {next}");
                tapust.wait_until(&format!("tab {position} shown"), || placed(&win) == [pane]);
            }
        }

        /// An open profile list shows the profiles found again, keeping the
        /// selected one, and the one chosen is the one it shows.
        #[test]
        #[cfg_attr(not(feature = "external-tests"), ignore = "runs sway and /bin/sh")]
        fn an_open_profile_list_shows_the_profiles_found_again() {
            headless::run("window::tests::sway::profiles_found_in_sway");
        }

        #[test]
        #[ignore = "run in a headless sway by an_open_profile_list_shows_the_profiles_found_again"]
        fn profiles_found_in_sway() {
            let mut tapust = Tapust::start(COMMAND, None);
            let config = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("a configuration directory")).join("tapust/config.toml");
            let first = std::fs::read_to_string(&config).expect("the configuration");
            let profiles = |names: &[&str]| {
                let list: Vec<String> =
                    names.iter().map(|name| format!("{{ name = \"{name}\", command = \"exec sleep 60\" }}")).collect();
                format!("{first}[profiles]\nlist = [{}]\n", list.join(", "))
            };
            std::fs::write(&config, profiles(&["One", "Two"])).expect("the configuration");
            tapust.app().reload_config();
            let win = first_window(&tapust);
            win.command(Command::NewWindow { cwd_of_active: false, at: NewAt::AfterLast });
            let open = || matches!(&*win.modal.borrow(), Some(Modal::List(List { kind: ListKind::Profiles(_), .. })));
            tapust.wait_until("the profile list", open);
            let titles = |win: &Window| match &*win.modal.borrow() {
                Some(Modal::List(list)) => {
                    let selected = list.entries[list.shown[list.selected]].title.clone();
                    (list.shown.iter().map(|&i| list.entries[i].title.clone()).collect::<Vec<_>>(), selected)
                }
                _ => panic!("no list"),
            };
            if let Some(Modal::List(list)) = &mut *win.modal.borrow_mut() {
                list.selected = 1;
            }
            assert_eq!(titles(&win), (vec!["One".to_owned(), "Two".to_owned()], "Two".to_owned()));
            // A profile appears before the others, as a newly installed program's would.
            std::fs::write(&config, profiles(&["Zero", "One", "Two"])).expect("the configuration");
            tapust.app().reload_config();
            win.profiles_found();
            assert_eq!(titles(&win), (vec!["Zero".to_owned(), "One".to_owned(), "Two".to_owned()], "Two".to_owned()));
            let index = match &*win.modal.borrow() {
                Some(Modal::List(list)) => list.shown[list.selected],
                _ => panic!("no list"),
            };
            win.list_chosen(index);
            let pane = win.state.borrow().session.active_pane();
            let started = win.state.borrow().panes.get(&pane).and_then(|p| p.profile.as_ref().map(|p| p.name.clone()));
            assert_eq!(started.as_deref(), Some("Two"));
        }

        /// With tab-bar.position = "bottom", the panes start at the top,
        /// the tab bar is under them, and a click on its first tab selects it.
        #[test]
        #[cfg_attr(not(feature = "external-tests"), ignore = "runs sway and /bin/sh")]
        fn a_tab_bar_at_the_bottom_is_under_the_panes() {
            headless::run("window::tests::sway::bottom_tab_bar_in_sway");
        }

        #[test]
        #[ignore = "run in a headless sway by a_tab_bar_at_the_bottom_is_under_the_panes"]
        fn bottom_tab_bar_in_sway() {
            let mut tapust = Tapust::start(COMMAND, None);
            let config = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("a configuration directory")).join("tapust/config.toml");
            let text = std::fs::read_to_string(&config).expect("the configuration");
            std::fs::write(&config, format!("{text}[tab-bar]\nposition = \"bottom\"\n")).expect("the configuration");
            tapust.app().reload_config();
            let win = first_window(&tapust);
            let first = win.state.borrow().session.active_pane();
            win.command(Command::NewWindow { cwd_of_active: false, at: NewAt::AfterLast });
            let second = win.state.borrow().session.active_pane();
            tapust.wait_until("the new tab shown", || placed(&win) == [second]);
            tapust.wait_until("the tab bar drawn", || win.tab_ranges.borrow().len() == 2);
            let (size, bar, bar_y, pane) = {
                let g = win.geometry.borrow();
                (g.size, g.tab_bar, g.tab_bar_y, g.panes[0].1)
            };
            assert!(bar > 0, "the tab bar shows with two tabs");
            assert_eq!(bar_y, (size.1 - bar) as i32, "the bar is at the bottom");
            assert_eq!(pane.1, 0, "the pane starts at the top");
            assert!(pane.1 + pane.3 as i32 <= bar_y, "the pane ends above the bar: {pane:?}");
            let x = win.tab_ranges.borrow()[0].1.0 + 10;
            win.pointer.set(Some((f64::from(x), f64::from(bar_y + 2))));
            win.mouse_button(ElementState::Pressed, MouseButton::Left);
            win.mouse_button(ElementState::Released, MouseButton::Left);
            tapust.wait_until("the first tab shown", || placed(&win) == [first]);
        }

        /// The panes of a tab selected again draw their content, also the one
        /// moved into a split: each pane's rectangle of the window's frame has
        /// its text, as bright as when the tab was set up.
        #[test]
        #[cfg_attr(not(feature = "external-tests"), ignore = "runs sway and /bin/sh")]
        fn panes_of_a_tab_selected_again_draw_their_content() {
            headless::run("window::tests::sway::tabs_drawn_in_sway");
        }

        #[test]
        #[ignore = "run in a headless sway by panes_of_a_tab_selected_again_draw_their_content"]
        fn tabs_drawn_in_sway() {
            let mut tapust = Tapust::start(COMMAND, None);
            let win = first_window(&tapust);
            let readable = win.os.borrow().as_ref().is_some_and(|os| os.surface.config().usage.contains(wgpu::TextureUsages::COPY_SRC));
            assert!(readable, "the window's frames cannot be read back");
            let frames = || win.shown.borrow().frames;
            // The bright pixels of each pane of the current tab, once a frame
            // showed them all with their text and no resize overlay, and no
            // frame followed for a while.
            let drawn = |tapust: &mut Tapust, what: &str| -> HashMap<PaneId, usize> {
                let mut panes = tab_panes(&win);
                panes.sort_unstable();
                let surfaces: Vec<Rc<Surface>> = panes.iter().map(|p| win.state.borrow().panes[p].surface.clone()).collect();
                tapust.wait_until(what, || {
                    let mut shown: Vec<PaneId> = win.shown.borrow().bright.keys().copied().collect();
                    shown.sort_unstable();
                    shown == panes
                        && panes.iter().all(|&p| printed(&win, p))
                        && surfaces.iter().all(|s| s.overlays().resize.is_none())
                });
                tapust.settle(frames);
                let bright = win.shown.borrow().bright.clone();
                for surface in &surfaces {
                    // A cursor or a label lights a cell or a few, the text far more.
                    let (cw, ch) = surface.cell_size().expect("the pane's cell size");
                    let count = bright[&surface.pane];
                    assert!(count > (10 * cw * ch) as usize, "{what}: pane {} has {count} bright pixels", surface.pane);
                }
                bright
            };
            let first = win.state.borrow().session.current();
            // The tab bar shows from the second tab on, which makes the first's
            // panes smaller: both tabs are set up with it.
            win.command(Command::NewWindow { cwd_of_active: false, at: NewAt::AfterLast });
            let second = win.state.borrow().session.current();
            win.command(Command::SelectWindow(first));
            win.command(split());
            let first_drawn = drawn(&mut tapust, "the first tab split");
            win.command(Command::SelectWindow(second));
            drawn(&mut tapust, "the second tab");
            // Its pane moves to the left of the split.
            win.command(split());
            let second_drawn = drawn(&mut tapust, "the second tab split");
            eprintln!("bright pixels when set up: {first_drawn:?}, {second_drawn:?}");
            for round in 0..6 {
                let (index, expected) = if round % 2 == 0 { (first, &first_drawn) } else { (second, &second_drawn) };
                win.command(Command::SelectWindow(index));
                let bright = drawn(&mut tapust, &format!("the tab selected again (round {round})"));
                eprintln!("round {round}: {bright:?}");
                for (pane, &count) in expected {
                    let now = bright[pane];
                    assert!(now * 10 >= count * 9, "pane {pane} has {now} bright pixels, {count} when set up (round {round})");
                }
            }
        }

        /// A pane shown again draws itself, also without the keyboard focus,
        /// as the panes beside the active one in a tab that gets selected: the
        /// headless sway gives the window no keyboard.
        #[test]
        #[cfg_attr(not(feature = "external-tests"), ignore = "runs sway and /bin/sh")]
        fn a_pane_shown_again_draws_itself() {
            headless::run("window::tests::sway::shown_again_in_sway");
        }

        #[test]
        #[ignore = "run in a headless sway by a_pane_shown_again_draws_itself"]
        fn shown_again_in_sway() {
            let mut tapust = Tapust::start(COMMAND, None);
            let win = first_window(&tapust);
            let (index, pane) = {
                let st = win.state.borrow();
                (st.session.current(), st.session.active_pane())
            };
            let surface = win.state.borrow().panes[&pane].surface.clone();
            tapust.wait_until("the first frame", || surface.renders.get() > 0);
            tapust.settle(|| surface.renders.get());
            assert!(!surface.focused.get(), "the pane has the focus");
            win.command(Command::NewWindow { cwd_of_active: false, at: NewAt::AfterLast });
            let other = win.state.borrow().session.current();
            for round in 0..5 {
                win.command(Command::SelectWindow(other));
                tapust.wait_until("the pane hidden", || !placed(&win).contains(&pane));
                tapust.settle(|| surface.renders.get());
                let before = surface.renders.get();
                win.command(Command::SelectWindow(index));
                tapust.wait_until(&format!("a frame of the pane shown again (round {round})"), || surface.renders.get() > before);
                tapust.settle(|| surface.renders.get());
            }
        }
    }
}
