//! tmux run in a pane as if it had been started there, in a session whose
//! pane runs the relay of the pane's program: the program waits aside until
//! the relay takes it, while the pane shows the tmux client, and goes on in
//! tmux from then. tmux detached or ended in the pane leaves it, and the
//! pane goes as one whose program ended does. `tapust back` takes the
//! program back, into the pane if that still shows tmux, or else into a
//! new tab.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use super::{Command, Effect, PaneId, State, Window};
use crate::control::{Moving, PaneInfo, client};
use crate::mainloop;
use crate::pty::{Handoff, PaneIo, Program, Pty};

/// What tells a request how a move ended.
type Reply = Sender<Result<(), String>>;

/// A pane's program waiting aside while tmux starts in the pane, until the
/// relay takes it.
pub(super) struct Away {
    /// The pane, which shows tmux meanwhile.
    pane: PaneId,
    io: PaneIo<term::Terminal>,
    /// Tells the request how the move ended.
    moved: Option<Reply>,
    /// tmux is taking it: the end of the handoff decides what follows.
    giving: bool,
    /// tmux ended in the pane while it was taking the program.
    ended: bool,
}

/// A program that went on in tmux from a pane of this window, while the
/// pane shows tmux for it, or while the program comes back.
pub(super) struct Moved {
    /// The pane that shows tmux for it; None once it closed, or if the
    /// program comes from elsewhere, for a new tab.
    pane: Option<PaneId>,
    /// Tells the request for it back how that ended, while it comes back.
    back: Option<Reply>,
}

/// A program taken back from its holder, which waits for `started`.
struct Back {
    pty: Pty,
    /// The size its state is for.
    cols: u16,
    rows: u16,
    pending: Vec<u8>,
    replay: Vec<u8>,
    taken: client::Taken,
}

/// A program taken back for a new tab's pane, which starts it once it has
/// its size.
pub(super) struct Coming {
    back: Back,
    reply: Reply,
}

/// The pids of the programs that moved into tmux from a window, and the
/// requests for them back.
pub(super) type Moves = HashMap<u32, Moved>;

/// Takes the program `pid` back on a thread of its own, up to its holder's
/// confirmation, and goes on with it on the main thread, in the window it
/// moved from.
fn take_back(pid: u32) {
    let fetching = std::thread::Builder::new().name("tmux-back".into()).spawn(move || {
        let back = fetch(pid);
        crate::app::with_window_awaiting(pid, move |window| window.came_back(pid, back));
    });
    if let Err(err) = fetching {
        let back = Err(format!("cannot take {pid} back: {err}"));
        crate::app::with_window_awaiting(pid, move |window| window.came_back(pid, back));
    }
}

/// Takes the program `pid` from the process that holds it, ready to go on
/// with before the holder lets it go.
fn fetch(pid: u32) -> Result<Back, String> {
    let socket = crate::handoff::holder_of(&client::dir()?, pid)?;
    let (handoff, taking) = client::take(&socket, pid)?;
    let Handoff { master, cols, rows, pending, replay } = handoff;
    let pty = Pty::adopt(master).map_err(|err| format!("cannot take {pid} back: {err}"))?;
    let taken = taking.confirm()?;
    Ok(Back { pty, cols, rows, pending, replay, taken })
}

/// Has the program `pid` that moved into tmux come back, unless it is
/// coming back already.
fn bring_back(moved: &mut Moved, pid: u32) -> Result<Moving, String> {
    if moved.back.is_some() {
        return Err(format!("{pid} is coming back already"));
    }
    let (reply, moving) = mpsc::channel();
    moved.back = Some(reply);
    take_back(pid);
    Ok(moving)
}

/// How long the program of a closed pane waits for tmux to take it, as
/// tmux may have started.
const FORSAKEN: Duration = Duration::from_secs(10);

/// The programs waiting aside for tmux, as `list` gives them.
pub(super) fn held_panes(st: &State) -> impl Iterator<Item = PaneInfo> + '_ {
    st.away.iter().filter(|(_, away)| away.io.shared.exited.get().is_none()).map(|(&pid, away)| {
        let (cols, rows, title) = {
            let term = away.io.shared.term.lock();
            (term.cols(), term.rows(), term.title().to_owned())
        };
        PaneInfo { pid, cols, rows, name: away.io.pty.foreground_name().unwrap_or_default(), title }
    })
}

/// Stops the program `pid` waiting aside for tmux, for the relay to take;
/// None if no program waits for it here.
pub(super) fn give(st: &mut State, pid: u32) -> Option<Result<Handoff, String>> {
    let away = st.away.get_mut(&pid)?;
    if away.io.shared.exited.get().is_some() {
        return Some(Err(format!("the program of {pid} ended")));
    }
    let given = away.io.hand_over().map_err(|err| err.to_string());
    away.giving = given.is_ok();
    Some(given)
}

/// The text a terminal shows, its lines joined by spaces.
fn screen_text(term: &term::Terminal) -> String {
    let line = |y: u16| {
        let mut text = String::new();
        for (x, cell) in term.row(y).iter().enumerate() {
            match cell.width() {
                term::Width::SpacerTail => {}
                _ if cell.has_grapheme() => text.push_str(term.grapheme(y, x as u16).unwrap_or_default()),
                _ => text.push(cell.char().unwrap_or(' ')),
            }
        }
        text.trim_end().to_owned()
    };
    (0..term.rows()).map(line).filter(|text| !text.is_empty()).collect::<Vec<_>>().join(" ")
}

impl Window {
    /// Runs tmux in the pane running `pid`, as if it had been started
    /// there: the program waits aside until the relay in tmux's session
    /// takes it. None if no pane of this window runs it.
    pub fn tmux_pane(&self, pid: u32) -> Option<Result<Moving, String>> {
        let mut guard = self.state.borrow_mut();
        let st = &mut *guard;
        let (&pane, p) = st.panes.iter_mut().find(|(_, p)| p.io.as_ref().is_some_and(|io| io.pty.pid() == pid))?;
        if st.away.values().any(|away| away.pane == pane) || st.moved.values().any(|moved| moved.pane == Some(pane)) {
            return Some(Err("tmux runs in the pane already".to_owned()));
        }
        let io = p.io.as_ref()?;
        if io.shared.exited.get().is_some() {
            return Some(Err(format!("the program of {pid} ended")));
        }
        let (cols, rows) = {
            let term = io.shared.term.lock();
            (term.cols(), term.rows())
        };
        let Some(cell) = p.surface.cell_size() else { return Some(Err("the pane has no size yet".to_owned())) };
        let cwd = io.pty.foreground_cwd().unwrap_or_else(|| p.cwd.clone());
        let client = match self.tmux_client(pane, pid, (cols, rows, cell), &cwd) {
            Ok(client) => client,
            Err(err) => return Some(Err(err)),
        };
        let program = p.io.replace(client)?;
        p.child_exited = false;
        if let Some(client) = &p.io {
            p.surface.attach(client.shared.clone());
            if let Some(name) = client.pty.foreground_name() {
                st.session.set_auto_name(pane, &name);
            }
        }
        let (moved, moving) = mpsc::channel();
        st.away.insert(pid, Away { pane, io: program, moved: Some(moved), giving: false, ended: false });
        Some(Ok(moving))
    }

    /// The tmux client that runs in `pane` for the program `pid`, in the
    /// pane's size and its program's directory.
    fn tmux_client(
        &self,
        pane: PaneId,
        pid: u32,
        (cols, rows, cell): (u16, u16, (u32, u32)),
        cwd: &Path,
    ) -> Result<PaneIo<term::Terminal>, String> {
        let mut argv: Vec<OsString> = vec!["tmux".into(), "new-session".into()];
        // The relay finds the program where this process has its socket,
        // whatever the server's environment.
        if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
            let mut set = OsString::from("XDG_RUNTIME_DIR=");
            set.push(dir);
            argv.extend(["-e".into(), set]);
        }
        argv.push("--".into());
        argv.extend(crate::handoff::relay_command(pid).map_err(|err| format!("cannot find tapust: {err}"))?);
        let blink = self.app.config().cursor_style_blink.unwrap_or(true);
        let fail = |err: std::io::Error| format!("cannot run tmux: {err}");
        let pty = Pty::spawn(Program::Argv(argv), blink, cols, rows, cell, cwd).map_err(fail)?;
        PaneIo::start(pty, self.new_terminal(cols, rows), move || mainloop::call(move || crate::app::wake(pane)))
            .map_err(fail)
    }

    /// Ends the handoff of the program `pid` waiting aside for tmux: taken,
    /// it goes on in tmux; else it waits on. False if no program waits for
    /// it here.
    pub(super) fn settle_away(self: &Rc<Self>, pid: u32, taken: bool) -> bool {
        let mut guard = self.state.borrow_mut();
        let st = &mut *guard;
        let Some(away) = st.away.get_mut(&pid) else { return false };
        away.giving = false;
        let (pane, ended) = (away.pane, away.ended);
        let shown = st.panes.contains_key(&pane);
        if taken {
            if let Some(away) = st.away.remove(&pid) {
                away.io.release();
                if let Some(moved) = away.moved {
                    let _ = moved.send(Ok(()));
                }
            }
            if shown {
                st.moved.insert(pid, Moved { pane: Some(pane), back: None });
            }
        } else if let Err(err) = away.io.resume(move || mainloop::call(move || crate::app::wake(pane))) {
            eprintln!("tapust: cannot go on with the program: {err}");
        }
        if !shown {
            // Its pane closed meanwhile: not taken, it goes as a closed
            // pane's program does.
            st.away.remove(&pid);
            return true;
        }
        drop(guard);
        if ended && !self.tmux_ended(pane) {
            self.close_pane(pane);
        }
        true
    }

    /// tmux ended in `pane` before the relay took its program, which comes
    /// back into the pane. False if no program of the pane waits aside: one
    /// that went on in tmux stays there, as tmux was only detached or ended
    /// in the pane, which goes as one whose program ended does.
    pub(super) fn tmux_ended(self: &Rc<Self>, pane: PaneId) -> bool {
        let mut guard = self.state.borrow_mut();
        let st = &mut *guard;
        let Some((&pid, away)) = st.away.iter_mut().find(|(_, away)| away.pane == pane) else { return false };
        if away.giving {
            away.ended = true;
            return true;
        }
        let Some(Away { io: program, moved, .. }) = st.away.remove(&pid) else { return false };
        let Some(p) = st.panes.get_mut(&pane) else { return true };
        let Some(client) = p.io.replace(program) else { return true };
        let (cols, rows, reason) = {
            let term = client.shared.term.lock();
            (term.cols(), term.rows(), screen_text(&term))
        };
        if let Some(moved) = moved {
            let _ = moved.send(Err(format!("tmux ended: {reason}")));
        }
        p.child_exited = false;
        if let Some(io) = &p.io {
            // In the pane's size, which may have changed meanwhile.
            io.shared.term.lock().resize(cols, rows);
            if let Some(cell) = p.surface.cell_size() {
                let _ = io.pty.resize(cols, rows, cell);
            }
            p.surface.attach(io.shared.clone());
            if let Some(name) = io.pty.foreground_name() {
                st.session.set_auto_name(pane, &name);
            }
        }
        drop(guard);
        drop(client);
        // What the program did meanwhile, its end too.
        self.wake(pane);
        true
    }

    /// Takes the program `pid` back from tmux into the pane of this window
    /// that shows tmux for it, or into a new tab if the pane closes
    /// meanwhile. None if no pane of this window shows tmux for it.
    pub fn back_pane(&self, pid: u32) -> Option<Result<Moving, String>> {
        let mut st = self.state.borrow_mut();
        if st.away.contains_key(&pid) {
            return Some(Err(format!("tmux has not taken {pid} yet")));
        }
        Some(bring_back(st.moved.get_mut(&pid)?, pid))
    }

    /// Takes the program `pid` back from tmux into a new tab of this window.
    pub fn back_here(&self, pid: u32) -> Result<Moving, String> {
        let mut st = self.state.borrow_mut();
        bring_back(st.moved.entry(pid).or_insert(Moved { pane: None, back: None }), pid)
    }

    /// Whether this window waits for the program `pid` to come back.
    pub fn awaits_back(&self, pid: u32) -> bool {
        self.state.borrow().moved.get(&pid).is_some_and(|moved| moved.back.is_some())
    }

    /// Whether a pane of this window runs `pid`.
    pub fn runs(&self, pid: u32) -> bool {
        self.state.borrow().panes.values().any(|p| p.io.as_ref().is_some_and(|io| io.pty.pid() == pid))
    }

    /// Whether this window has the focus.
    pub fn has_focus(&self) -> bool {
        self.active.get()
    }

    /// Goes on with the program `pid` taken back: in its pane if that still
    /// shows tmux, or else in a new tab. If it could not come back, it goes
    /// on in tmux, and the request hears why.
    fn came_back(self: &Rc<Self>, pid: u32, back: Result<Back, String>) {
        let mut guard = self.state.borrow_mut();
        let st = &mut *guard;
        let Some(moved) = st.moved.get_mut(&pid) else { return };
        let Some(reply) = moved.back.take() else { return };
        let pane = moved.pane.filter(|pane| st.panes.contains_key(pane));
        // Kept only for the pane that still shows tmux for it.
        if back.is_ok() || pane.is_none() {
            st.moved.remove(&pid);
        }
        let back = match back {
            Ok(back) => back,
            Err(err) => {
                let _ = reply.send(Err(err));
                return;
            }
        };
        drop(guard);
        match pane {
            Some(pane) => self.back_into(pane, back, reply),
            None => self.back_into_new_tab(back, reply),
        }
    }

    /// The program taken back as the I/O of a pane of `cols` by `rows`
    /// cells, with its holder's confirmation, to tell once it is in place.
    fn back_io(&self, pane: PaneId, back: Back, cols: u16, rows: u16) -> Result<(PaneIo<term::Terminal>, client::Taken), String> {
        let mut terminal = self.new_terminal(back.cols, back.rows);
        terminal.feed(&back.replay);
        terminal.resize(cols, rows);
        let wake = move || mainloop::call(move || crate::app::wake(pane));
        let io = PaneIo::start(back.pty, terminal, wake).map_err(|err| format!("cannot take the program back: {err}"))?;
        io.shared.write(&back.pending);
        Ok((io, back.taken))
    }

    /// Goes on with the program taken back in `pane`, in place of the tmux
    /// client there.
    fn back_into(self: &Rc<Self>, pane: PaneId, back: Back, reply: Reply) {
        let mut guard = self.state.borrow_mut();
        let st = &mut *guard;
        let Some(p) = st.panes.get_mut(&pane) else { return };
        let Some((cols, rows)) = p.io.as_ref().map(|client| {
            let term = client.shared.term.lock();
            (term.cols(), term.rows())
        }) else {
            return;
        };
        let (io, taken) = match self.back_io(pane, back, cols, rows) {
            Ok(started) => started,
            Err(err) => {
                let _ = reply.send(Err(err));
                return;
            }
        };
        let client = p.io.replace(io);
        p.child_exited = false;
        taken.started();
        if let Some(io) = &mut p.io {
            io.pty.hold();
            if let Some(cell) = p.surface.cell_size() {
                let _ = io.pty.resize(cols, rows, cell);
            }
            p.surface.attach(io.shared.clone());
            if let Some(name) = io.pty.foreground_name() {
                st.session.set_auto_name(pane, &name);
            }
        }
        drop(guard);
        drop(client);
        let _ = reply.send(Ok(()));
        self.wake(pane);
    }

    /// Goes on with the program taken back in a new tab, whose pane starts
    /// it once it has its size.
    fn back_into_new_tab(self: &Rc<Self>, back: Back, reply: Reply) {
        let command = Command::NewWindow { cwd_of_active: true, at: self.new_tab_at() };
        let out = self.state.borrow_mut().session.command(&command);
        let pane = out.effects.iter().find_map(|effect| match effect {
            Effect::Spawn { pane, .. } => Some(*pane),
            _ => None,
        });
        let Some(pane) = pane else {
            let _ = reply.send(Err(out.error.unwrap_or_else(|| "no new tab for the program".to_owned())));
            return;
        };
        self.state.borrow_mut().coming.insert(pane, Coming { back, reply });
        self.apply(out.effects);
        self.queue_reconcile();
    }

    /// Starts the program taken back in the new tab's `pane`, which got its
    /// size. If it cannot start, it goes on in tmux, and the tab closes.
    pub(super) fn start_coming(&self, st: &mut State, pane: PaneId, coming: Coming, size: (u16, u16, (u32, u32))) {
        let Coming { back, reply } = coming;
        let (cols, rows, cell) = size;
        let Some(p) = st.panes.get_mut(&pane) else { return };
        match self.back_io(pane, back, cols, rows) {
            Ok((mut io, taken)) => {
                taken.started();
                io.pty.hold();
                let _ = io.pty.resize(cols, rows, cell);
                if let Some(name) = io.pty.foreground_name() {
                    st.session.set_auto_name(pane, &name);
                }
                p.surface.attach(io.shared.clone());
                p.io = Some(io);
                let _ = reply.send(Ok(()));
                // What the program did meanwhile.
                mainloop::call(move || crate::app::wake(pane));
            }
            Err(err) => {
                let _ = reply.send(Err(err));
                crate::app::with_window_of(pane, move |window| window.close_pane(pane));
            }
        }
    }

    /// `pane` closed: a program of it still waiting aside waits a while
    /// longer for tmux, then goes with the pane; one in tmux goes on there,
    /// or comes into a new tab if it is coming back; and one coming back
    /// into the pane of a new tab goes on in tmux.
    pub(super) fn pane_left(self: &Rc<Self>, pane: PaneId) {
        let mut st = self.state.borrow_mut();
        st.moved.retain(|_, moved| moved.pane != Some(pane) || moved.back.is_some());
        for moved in st.moved.values_mut().filter(|moved| moved.pane == Some(pane)) {
            moved.pane = None;
        }
        if let Some(coming) = st.coming.remove(&pane) {
            let _ = coming.reply.send(Err("the tab closed before the program came back".to_owned()));
        }
        let Some(&pid) = st.away.iter().find(|(_, away)| away.pane == pane).map(|(pid, _)| pid) else { return };
        drop(st);
        let window = Rc::downgrade(self);
        mainloop::timeout_once(FORSAKEN, move || {
            if let Some(window) = window.upgrade() {
                window.forsake(pid);
            }
        });
    }

    /// Lets the program `pid` of a closed pane go, unless tmux took it or is
    /// taking it: it hangs up as a closed pane's program does.
    fn forsake(&self, pid: u32) {
        let mut st = self.state.borrow_mut();
        if st.away.get(&pid).is_some_and(|away| !away.giving) {
            st.away.remove(&pid);
        }
    }
}
