//! tmux run in a pane as if it had been started there, in a session whose
//! pane runs the relay of the pane's program: the program waits aside until
//! the relay takes it, while the pane shows the tmux client.

use std::ffi::OsString;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use super::{PaneId, State, Window};
use crate::control::{Moving, PaneInfo};
use crate::mainloop;
use crate::pty::{Handoff, PaneIo, Program, Pty};

/// A pane's program while tmux runs in the pane.
pub(super) struct Away {
    /// The pane, which shows tmux meanwhile.
    pane: PaneId,
    /// The program's I/O until tmux takes it.
    io: Option<PaneIo<term::Terminal>>,
    /// Tells the request how the move ended.
    moved: Option<Sender<Result<(), String>>>,
    /// tmux is taking it: the end of the handoff decides what follows.
    giving: bool,
    /// tmux ended in the pane while it was taking the program.
    ended: bool,
}

/// How long the program of a closed pane waits for tmux to take it, as
/// tmux may have started.
const FORSAKEN: Duration = Duration::from_secs(10);

/// The programs waiting aside for tmux, as `list` gives them.
pub(super) fn held_panes(st: &State) -> impl Iterator<Item = PaneInfo> + '_ {
    st.away.iter().filter_map(|(&pid, away)| {
        let io = away.io.as_ref().filter(|io| io.shared.exited.get().is_none())?;
        let (cols, rows, title) = {
            let term = io.shared.term.lock();
            (term.cols(), term.rows(), term.title().to_owned())
        };
        Some(PaneInfo { pid, cols, rows, name: io.pty.foreground_name().unwrap_or_default(), title })
    })
}

/// Stops the program `pid` waiting aside for tmux, for the relay to take;
/// None if no program waits for it here.
pub(super) fn give(st: &mut State, pid: u32) -> Option<Result<Handoff, String>> {
    let away = st.away.get_mut(&pid)?;
    let io = away.io.as_mut()?;
    if io.shared.exited.get().is_some() {
        return Some(Err(format!("the program of {pid} ended")));
    }
    let given = io.hand_over().map_err(|err| err.to_string());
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
        if st.away.values().any(|away| away.pane == pane) {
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
        let program = p.io.replace(client);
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
    /// it moved; else it waits on. False if no program waits for it here.
    pub(super) fn settle_away(self: &Rc<Self>, pid: u32, taken: bool) -> bool {
        let mut guard = self.state.borrow_mut();
        let st = &mut *guard;
        let Some(away) = st.away.get_mut(&pid).filter(|away| away.io.is_some()) else { return false };
        away.giving = false;
        let pane = away.pane;
        if taken {
            if let Some(io) = away.io.take() {
                io.release();
            }
            if let Some(moved) = away.moved.take() {
                let _ = moved.send(Ok(()));
            }
        } else if let Some(io) = &mut away.io
            && let Err(err) = io.resume(move || mainloop::call(move || crate::app::wake(pane)))
        {
            eprintln!("tapust: cannot go on with the program: {err}");
        }
        let ended = away.ended;
        if !st.panes.contains_key(&pane) {
            // Its pane closed meanwhile: taken, it goes on in tmux; else it
            // goes as a closed pane's program does.
            st.away.remove(&pid);
            return true;
        }
        drop(guard);
        if ended && !self.tmux_ended(pane) {
            self.close_pane(pane);
        }
        true
    }

    /// tmux ended in `pane`: a program still waiting aside comes back to
    /// it. False if no program of the pane is away, or tmux took it.
    pub(super) fn tmux_ended(self: &Rc<Self>, pane: PaneId) -> bool {
        let mut guard = self.state.borrow_mut();
        let st = &mut *guard;
        let Some((&pid, away)) = st.away.iter_mut().find(|(_, away)| away.pane == pane) else { return false };
        if away.giving {
            away.ended = true;
            return true;
        }
        let Some(program) = away.io.take() else {
            st.away.remove(&pid);
            return false;
        };
        let moved = away.moved.take();
        st.away.remove(&pid);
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

    /// `pane` closed: a program of it still waiting aside waits a while
    /// longer for tmux, then goes with the pane.
    pub(super) fn pane_left(self: &Rc<Self>, pane: PaneId) {
        let mut st = self.state.borrow_mut();
        let Some((&pid, away)) = st.away.iter().find(|(_, away)| away.pane == pane) else { return };
        if away.io.is_none() {
            // It goes on in tmux.
            st.away.remove(&pid);
            return;
        }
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
        if st.away.get(&pid).is_some_and(|away| away.io.is_some() && !away.giving) {
            st.away.remove(&pid);
        }
    }
}
