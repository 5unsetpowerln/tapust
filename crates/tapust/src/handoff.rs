//! Moving panes between the processes that hold them, for working on a
//! pane from elsewhere, as over ssh in tmux: `tapust panes` lists the panes
//! of this user's tapust processes, and `tapust take [PID]` has tmux run in
//! the pane running PID, or in the pane it runs in, as if it had been
//! started there, with the pane's program going on in tmux's session.
//! `tapust back [PID]` takes such a program back to tapust.
//! tmux cannot run a program started outside it, so `tapust relay PID` in
//! that session's pane holds the PTY of the pane running PID and relays
//! between it and the tmux pane. It answers on a socket of its own as
//! tapust does, so that the pane can move on from there.

use std::borrow::Borrow;
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, FromRawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, mpsc};

use parking_lot::Mutex;

use crate::control::{self, Host, PaneInfo, client};
use crate::pty::{Feed, Handoff, PaneIo, Pty};

/// Prints the panes of this user's processes that hold panes, one a line.
pub fn list() -> Result<(), String> {
    for line in lines_in(&client::dir()?) {
        println!("{line}");
    }
    Ok(())
}

/// The lines `tapust panes` prints for the sockets in `dir`: each pane's
/// program pid, size, foreground program and title, in the order of the
/// pids. A process that does not answer is told on stderr.
fn lines_in(dir: &Path) -> Vec<String> {
    let mut panes = Vec::new();
    for socket in client::sockets_in(dir) {
        match client::panes(&socket) {
            Ok(found) => panes.extend(found),
            Err(err) => eprintln!("tapust: {err}"),
        }
    }
    panes.sort_by_key(|pane| pane.pid);
    let line = |pane: &crate::control::PaneInfo| {
        let size = format!("{}x{}", pane.cols, pane.rows);
        format!("{:<8} {size:<9} {:<15} {}", pane.pid, pane.name, pane.title).trim_end().to_owned()
    };
    panes.iter().map(line).collect()
}

/// The command that relays the pane running `pid` to the terminal it runs
/// in, which tapust has tmux run in the session it makes for the pane.
pub fn relay_command(pid: u32) -> std::io::Result<Vec<OsString>> {
    #[cfg(test)]
    if let Some(command) = tests::relay_by_test(pid) {
        return Ok(command);
    }
    Ok(vec![std::env::current_exe()?.into_os_string(), "relay".into(), pid.to_string().into()])
}

/// Goes on with the pane running `pid` in the terminal this runs in, until
/// its program ends, another process takes it, or the terminal goes.
pub fn relay_pane(pid: u32) -> Result<(), String> {
    relay(&holder_of(&client::dir()?, pid)?, pid)
}

/// Has tmux run in the pane running `pid`, or else in the pane this runs
/// in, as if it had been started there: once this returns, the pane's
/// program goes on in tmux's session.
pub fn take(pid: Option<u32>) -> Result<(), String> {
    let pid = match pid {
        Some(pid) => pid,
        None => own_pane()?,
    };
    client::tmux(&holder_of(&client::dir()?, pid)?, pid)
}

/// Takes the program `pid`, or else the program of the pane this runs in,
/// back from tmux to the tapust it moved from, or, if that is gone, to the
/// tapust of the pane this runs in: once this returns, the program runs in
/// a pane of tapust.
pub fn back(pid: Option<u32>) -> Result<(), String> {
    let pid = match pid {
        Some(pid) => pid,
        None => own_pane()?,
    };
    let here = std::env::var_os(control::ENV).map(PathBuf::from);
    back_in(&client::dir()?, pid, here.as_deref())
}

/// Takes the program `pid` back with the processes whose sockets are in
/// `dir`: the relay that holds it tells the tapust it came from, which
/// takes it, or else the tapust at `here` does.
fn back_in(dir: &Path, pid: u32, here: Option<&Path>) -> Result<(), String> {
    let origin = client::origin(&holder_of(dir, pid)?, pid)?;
    if client::panes(&origin).is_ok() {
        return client::back(&origin, pid);
    }
    match here.filter(|here| *here != origin) {
        Some(here) => client::back(here, pid),
        None => Err(format!("the tapust {pid} moved from is gone; tapust back {pid} in a pane of tapust takes it there")),
    }
}

/// The program of the pane this runs in, which leads the session of the
/// pane's PTY as a pane's program does.
fn own_pane() -> Result<u32, String> {
    let leader = unsafe { libc::getsid(0) };
    u32::try_from(leader).map_err(|_| format!("cannot find the pane this runs in: {}", std::io::Error::last_os_error()))
}

/// The socket in `dir` of the process that holds the pane running `pid`.
pub(crate) fn holder_of(dir: &Path, pid: u32) -> Result<PathBuf, String> {
    let holds = |socket: &PathBuf| client::panes(socket).is_ok_and(|panes| panes.iter().any(|pane| pane.pid == pid));
    let holder = client::sockets_in(dir).into_iter().find(holds);
    holder.ok_or_else(|| format!("no pane runs {pid}; tapust panes lists the panes"))
}

/// What the relay's main thread hears of.
enum Event {
    /// The pane's I/O thread has news, which may be that the program ended.
    News,
    /// The terminal here changed its size.
    Resized,
    /// The terminal here is gone, or the relay was asked to stop.
    Closed,
    /// Another process took the pane.
    Taken,
}

/// The program's output, which goes as it is to the terminal here, which
/// answers the program's queries itself, and into a terminal of the
/// relay's own, whose state another holder gets.
struct Relay {
    term: term::Terminal,
    out: File,
}

impl Feed for Relay {
    fn feed(&mut self, bytes: &[u8]) {
        self.term.feed(bytes);
        // A terminal that is gone is heard of from its input.
        let _ = self.out.write_all(bytes);
    }

    fn take_replies(&mut self) -> Option<Vec<u8>> {
        let _ = self.term.take_replies();
        None
    }

    fn take_news(&mut self) -> bool {
        let _ = self.term.take_news();
        false
    }
}

impl Borrow<term::Terminal> for Relay {
    fn borrow(&self) -> &term::Terminal {
        &self.term
    }
}

/// The pane the relay holds until another process takes it, and what tells
/// the relay's main thread.
struct Holding {
    pane: Mutex<Option<PaneIo<Relay>>>,
    events: mpsc::Sender<Event>,
    /// The socket of the process the pane was taken from.
    origin: PathBuf,
}

impl Holding {
    /// What the pane's I/O thread runs when it has news.
    fn notify(&self) -> impl Fn() + Send + 'static {
        let events = self.events.clone();
        move || {
            let _ = events.send(Event::News);
        }
    }
}

/// The relay's answers to the requests of its socket.
struct Holder(Arc<Holding>);

impl Host for Holder {
    fn save_layout(&self, _: &Path) -> Result<(), String> {
        Err("tapust relay holds a pane and no layout".to_owned())
    }

    fn tmux(&self, _: u32) -> Result<control::Moving, String> {
        Err("the pane is in tmux already".to_owned())
    }

    fn origin(&self, pid: u32) -> Result<PathBuf, String> {
        let pane = self.0.pane.lock();
        match &*pane {
            Some(io) if io.pty.pid() == pid => Ok(self.0.origin.clone()),
            _ => Err(format!("no pane runs {pid}")),
        }
    }

    fn panes(&self) -> Vec<PaneInfo> {
        let pane = self.0.pane.lock();
        let info = |io: &PaneIo<Relay>| {
            let relay = io.shared.term.lock();
            let (cols, rows, title) = (relay.term.cols(), relay.term.rows(), relay.term.title().to_owned());
            PaneInfo { pid: io.pty.pid(), cols, rows, name: io.pty.foreground_name().unwrap_or_default(), title }
        };
        pane.iter().map(info).collect()
    }

    fn give(&self, pid: u32) -> Result<Handoff, String> {
        let mut pane = self.0.pane.lock();
        let io = pane.as_mut().filter(|io| io.pty.pid() == pid).ok_or_else(|| format!("no pane runs {pid}"))?;
        io.hand_over().map_err(|err| format!("cannot hand the pane over: {err}"))
    }

    fn settle(&self, pid: u32, taken: bool) {
        let mut pane = self.0.pane.lock();
        let Some(mut io) = pane.take_if(|io| io.pty.pid() == pid) else {
            return;
        };
        if taken {
            io.release();
            let _ = self.0.events.send(Event::Taken);
        } else if let Err(err) = io.resume(self.0.notify()) {
            eprintln!("tapust: cannot go on with the pane: {err}");
            let _ = self.0.events.send(Event::Closed);
        } else {
            *pane = Some(io);
        }
    }
}

/// Takes the pane running `pid` from the process at `socket`, and relays
/// between it and the terminal here until the pane goes.
fn relay(socket: &Path, pid: u32) -> Result<(), String> {
    let fail = |err: std::io::Error| format!("cannot relay: {err}");
    let (cols, rows, cell) = size().map_err(|err| format!("tapust relay runs in a terminal: {err}"))?;
    let (handoff, taking) = client::take(socket, pid)?;
    // What can fail is made ready before the holder stops for good, so that
    // a failure leaves the pane running with it.
    let pty = Pty::adopt(handoff.master).map_err(fail)?;
    let scrollback = crate::config::Config::default().scrollback_lines;
    let mut term = term::Terminal::new(handoff.cols, handoff.rows, scrollback);
    term.feed(&handoff.replay);
    term.resize(cols, rows);
    // The pane's state at the size here, which the terminal here shows first.
    let screen = term.replay();
    let mut out = File::from(std::io::stdout().as_fd().try_clone_to_owned().map_err(fail)?);
    let relay = Relay { term, out: out.try_clone().map_err(fail)? };
    let raw = Raw::enter().map_err(fail)?;
    let (events, heard) = mpsc::channel();
    let holding = Arc::new(Holding { pane: Mutex::new(None), events, origin: socket.to_owned() });
    control::listen_threaded(Holder(holding.clone()))?;
    let _listening = Listening;
    hear_signals(holding.events.clone()).map_err(fail)?;
    let taken = taking.confirm()?;
    // Until the relay tells the holder that the pane runs here, a failure
    // leaves it to the holder, which kept its copy of the PTY.
    out.write_all(&screen).map_err(fail)?;
    let io = PaneIo::start(pty, relay, holding.notify()).map_err(fail)?;
    io.shared.write(&handoff.pending);
    *holding.pane.lock() = Some(io);
    let input = holding.clone();
    std::thread::Builder::new().name("input".into()).spawn(move || relay_input(&input)).map_err(fail)?;
    taken.started();
    // The program is the relay's from here, hung up if the relay goes.
    if let Some(io) = &mut *holding.pane.lock() {
        io.pty.hold();
        let _ = io.pty.resize(cols, rows, cell);
    }
    let moved_on = loop {
        match heard.recv() {
            Ok(Event::News) => {
                if holding.pane.lock().as_ref().is_some_and(|io| io.shared.exited.get().is_some()) {
                    break false;
                }
            }
            Ok(Event::Resized) => {
                if let (Some(io), Ok((cols, rows, cell))) = (&*holding.pane.lock(), size()) {
                    io.shared.term.lock().term.resize(cols, rows);
                    let _ = io.pty.resize(cols, rows, cell);
                }
            }
            Ok(Event::Taken) => break true,
            Ok(Event::Closed) | Err(_) => break false,
        }
    };
    // A program still here is hung up.
    drop(holding.pane.lock().take());
    if moved_on {
        // The pane goes on elsewhere: the terminal here leaves its modes.
        let _ = out.write_all(b"\x1b[?1049l\x1bc");
    }
    drop(raw);
    Ok(())
}

/// Removes the relay's socket when dropped.
struct Listening;

impl Drop for Listening {
    fn drop(&mut self) {
        control::remove();
    }
}

/// Writes what is typed here to the program, until the terminal here is
/// gone or another process took the pane.
fn relay_input(holding: &Holding) {
    let mut input = std::io::stdin().lock();
    let mut bytes = [0u8; 4096];
    loop {
        let n = match input.read(&mut bytes) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        match &*holding.pane.lock() {
            Some(io) => io.shared.write(&bytes[..n]),
            None => return,
        }
    }
    let _ = holding.events.send(Event::Closed);
}

/// The size of the terminal here: its cells, and the pixels of a cell.
fn size() -> std::io::Result<(u16, u16, (u32, u32))> {
    // SAFETY: plain data, which TIOCGWINSZ fills.
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: the process's standard input, and a winsize to fill.
    if unsafe { libc::ioctl(libc::STDIN_FILENO, libc::TIOCGWINSZ, &mut size) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    let (cols, rows) = (size.ws_col.max(1), size.ws_row.max(1));
    Ok((cols, rows, (u32::from(size.ws_xpixel / cols), u32::from(size.ws_ypixel / rows))))
}

/// The terminal here in raw mode until dropped: the keys go to the program
/// as they are typed, and its output comes out as it is.
struct Raw(libc::termios);

impl Raw {
    fn enter() -> std::io::Result<Raw> {
        // SAFETY: plain data, which tcgetattr fills.
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: the process's standard input, and a termios to fill.
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut saved) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
        let mut raw = saved;
        // SAFETY: a termios to change.
        unsafe { libc::cfmakeraw(&mut raw) };
        // SAFETY: the process's standard input, and the mode to set.
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Raw(saved))
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        // SAFETY: the mode saved from the same terminal.
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSADRAIN, &self.0) };
    }
}

/// The writing end of the pipe that tells of the relay's signals, for the
/// handler.
static SIGNALLED: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(signal: libc::c_int) {
    let byte: u8 = if signal == libc::SIGWINCH { b'w' } else { b'q' };
    let fd = SIGNALLED.load(Ordering::Relaxed);
    // SAFETY: write is async-signal-safe, and the pipe does not block.
    unsafe { libc::write(fd, (&raw const byte).cast(), 1) };
}

/// Tells `events` when the terminal here changes its size, and when the
/// relay is asked to stop: SIGHUP as the terminal goes, or SIGTERM.
fn hear_signals(events: mpsc::Sender<Event>) -> std::io::Result<()> {
    let mut fds = [0; 2];
    // SAFETY: two descriptors for the pipe, closed on exec.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the pipe's reading end, owned from here on.
    let mut read = unsafe { File::from_raw_fd(fds[0]) };
    // SAFETY: the pipe's writing end, which the handler must not wait on.
    unsafe { libc::fcntl(fds[1], libc::F_SETFL, libc::O_NONBLOCK) };
    SIGNALLED.store(fds[1], Ordering::Relaxed);
    for signal in [libc::SIGWINCH, libc::SIGHUP, libc::SIGTERM] {
        // SAFETY: plain data: an empty mask, and no flags but those set below.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // Reading the terminal goes on after a resize.
        action.sa_flags = libc::SA_RESTART;
        // SAFETY: a handler that only writes to the pipe.
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    std::thread::Builder::new().name("signals".into()).spawn(move || {
        let mut bytes = [0u8; 64];
        while let Ok(n @ 1..) = read.read(&mut bytes) {
            for byte in &bytes[..n] {
                let event = if *byte == b'w' { Event::Resized } else { Event::Closed };
                if events.send(event).is_err() {
                    return;
                }
            }
        }
    })?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::process::Command;
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::control::tests::{OnePane, contains, wait_for_text};

    /// Panes to list, which it does not give.
    struct Fixed(Vec<PaneInfo>);

    impl Host for Fixed {
        fn save_layout(&self, _: &Path) -> Result<(), String> {
            Err("no layout here".to_owned())
        }

        fn panes(&self) -> Vec<PaneInfo> {
            self.0.clone()
        }

        fn give(&self, _: u32) -> Result<Handoff, String> {
            Err("not here".to_owned())
        }

        fn settle(&self, _: u32, _: bool) {}
    }

    fn pane(pid: u32, name: &str, title: &str) -> PaneInfo {
        PaneInfo { pid, cols: 80, rows: 24, name: name.to_owned(), title: title.to_owned() }
    }

    /// The panes of every socket come in the order of their pids, and a
    /// socket nobody listens at is passed over.
    #[test]
    fn panes_are_listed() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-handoff/list");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        crate::control::bind(&dir.join("1.sock"), Fixed(vec![pane(300, "vim", "notes.md"), pane(7, "fish", "")])).unwrap();
        crate::control::bind(&dir.join("2.sock"), Fixed(vec![pane(42, "htop", "a % b")])).unwrap();
        drop(std::os::unix::net::UnixListener::bind(dir.join("3.sock")).unwrap());
        std::fs::write(dir.join("notes.txt"), "not a socket").unwrap();
        assert_eq!(
            lines_in(&dir),
            [
                "7        80x24     fish",
                "42       80x24     htop            a % b",
                "300      80x24     vim             notes.md",
            ]
        );
    }

    /// What `relay_command` gives in a test, whose binary is no tapust:
    /// with `RELAY`, the relay as the test binary runs it; with `END`, a
    /// command that ends at once; else tapust's own.
    pub(crate) static RELAY_BY_TEST: AtomicU8 = AtomicU8::new(0);
    pub(crate) const RELAY: u8 = 1;
    pub(crate) const END: u8 = 2;

    pub(crate) fn relay_by_test(pid: u32) -> Option<Vec<OsString>> {
        match RELAY_BY_TEST.load(Ordering::Relaxed) {
            RELAY => Some(test_relay(pid)),
            END => Some(vec!["true".into()]),
            _ => None,
        }
    }

    /// `tapust relay pid` as the test binary runs it.
    fn test_relay(pid: u32) -> Vec<OsString> {
        let exe = std::env::current_exe().expect("the test binary");
        let mut command = vec!["env".into(), format!("TAPUST_TEST_RELAY={pid}").into(), exe.into_os_string()];
        command.extend(["--exact", "handoff::tests::relay_in_a_tmux_pane", "--ignored", "--nocapture", "--test-threads=1"].map(OsString::from));
        command
    }

    /// Holds one pane, of `pid`, and tells the test of each request for
    /// tmux, which it answers `ok`.
    struct Takes {
        pid: u32,
        asked: Mutex<std::sync::mpsc::Sender<u32>>,
    }

    impl Host for Takes {
        fn save_layout(&self, _: &Path) -> Result<(), String> {
            Err("no layout here".to_owned())
        }

        fn panes(&self) -> Vec<PaneInfo> {
            vec![PaneInfo { pid: self.pid, cols: 80, rows: 24, name: "sh".to_owned(), title: String::new() }]
        }

        fn give(&self, _: u32) -> Result<crate::pty::Handoff, String> {
            Err("not given here".to_owned())
        }

        fn settle(&self, _: u32, _: bool) {}

        fn tmux(&self, pid: u32) -> Result<control::Moving, String> {
            let _ = self.asked.lock().send(pid);
            let (moved, moving) = std::sync::mpsc::channel();
            let _ = moved.send(Ok(()));
            Ok(moving)
        }
    }

    /// `tapust take` typed in a pane asks for tmux in that pane, whose
    /// program leads its session: the shell, not tapust take itself.
    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs /bin/sh")]
    fn take_in_a_pane_asks_for_its_own() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-handoff/take");
        let _ = std::fs::remove_dir_all(&dir);
        let runtime = dir.join("run");
        std::fs::create_dir_all(runtime.join("tapust")).unwrap();
        let exe = std::env::current_exe().expect("the test binary");
        let line = format!(
            "read go; '{}' --exact handoff::tests::take_in_a_pane --ignored --nocapture --test-threads=1; echo done $?",
            exe.display()
        );
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(line).env("XDG_RUNTIME_DIR", &runtime);
        let pty = Pty::spawn_command(command, 80, 24, (8, 16), Path::new("/")).unwrap();
        let io = PaneIo::start(pty, term::Terminal::new(80, 24, 1000), || {}).unwrap();
        let (asked, asks) = std::sync::mpsc::channel();
        control::bind(&runtime.join("tapust/holder.sock"), Takes { pid: io.pty.pid(), asked: Mutex::new(asked) }).unwrap();
        io.shared.write(b"go\r");
        wait_for_text(&io.shared, "done 0");
        assert_eq!(asks.try_recv(), Ok(io.pty.pid()));
    }

    /// `tapust take` as the test above runs it in its pane.
    #[test]
    #[ignore = "take_in_a_pane_asks_for_its_own runs it in a pane"]
    fn take_in_a_pane() {
        take(None).expect("tapust take");
    }

    /// A relay that holds the program `pid` in tmux, which it took from
    /// the process at `origin`.
    struct Relays {
        pid: u32,
        origin: PathBuf,
    }

    impl Host for Relays {
        fn save_layout(&self, _: &Path) -> Result<(), String> {
            Err("no layout here".to_owned())
        }

        fn panes(&self) -> Vec<PaneInfo> {
            vec![pane(self.pid, "sh", "")]
        }

        fn give(&self, _: u32) -> Result<Handoff, String> {
            Err("not given here".to_owned())
        }

        fn settle(&self, _: u32, _: bool) {}

        fn origin(&self, pid: u32) -> Result<PathBuf, String> {
            if pid == self.pid { Ok(self.origin.clone()) } else { Err(format!("no pane runs {pid}")) }
        }
    }

    /// A tapust that holds no pane, and tells the test of each program it
    /// is asked to take back, which comes back at once.
    struct Backs(Mutex<std::sync::mpsc::Sender<u32>>);

    impl Host for Backs {
        fn save_layout(&self, _: &Path) -> Result<(), String> {
            Err("no layout here".to_owned())
        }

        fn panes(&self) -> Vec<PaneInfo> {
            Vec::new()
        }

        fn give(&self, _: u32) -> Result<Handoff, String> {
            Err("not given here".to_owned())
        }

        fn settle(&self, _: u32, _: bool) {}

        fn back(&self, pid: u32) -> Result<control::Moving, String> {
            let _ = self.0.lock().send(pid);
            let (moved, moving) = std::sync::mpsc::channel();
            let _ = moved.send(Ok(()));
            Ok(moving)
        }
    }

    /// A fresh directory for a test's sockets.
    fn sockets_dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-handoff").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A program goes back to the tapust it moved from, which the relay
    /// holding it tells; once that is gone, to the tapust of the pane the
    /// request is typed in; and with neither, nowhere, as told.
    #[test]
    fn back_goes_to_the_tapust_the_program_moved_from() {
        let dir = sockets_dir("back");
        let others = sockets_dir("back-others");
        let (origin_asked, origin_asks) = std::sync::mpsc::channel();
        let (here_asked, here_asks) = std::sync::mpsc::channel();
        control::bind(&dir.join("1.sock"), Backs(Mutex::new(origin_asked))).unwrap();
        control::bind(&dir.join("2.sock"), Relays { pid: 42, origin: dir.join("1.sock") }).unwrap();
        control::bind(&others.join("here.sock"), Backs(Mutex::new(here_asked))).unwrap();
        assert_eq!(back_in(&dir, 42, Some(&others.join("here.sock"))), Ok(()));
        assert_eq!(origin_asks.try_recv(), Ok(42));
        assert!(here_asks.try_recv().is_err(), "asked here too");
        control::bind(&dir.join("3.sock"), Relays { pid: 43, origin: dir.join("gone.sock") }).unwrap();
        assert_eq!(back_in(&dir, 43, Some(&others.join("here.sock"))), Ok(()));
        assert_eq!(here_asks.try_recv(), Ok(43));
        assert!(origin_asks.try_recv().is_err(), "asked where it did not come from");
        let gone = "the tapust 43 moved from is gone; tapust back 43 in a pane of tapust takes it there".to_owned();
        assert_eq!(back_in(&dir, 43, None), Err(gone.clone()));
        assert_eq!(back_in(&dir, 43, Some(&dir.join("gone.sock"))), Err(gone));
        assert_eq!(back_in(&dir, 44, None), Err("no pane runs 44; tapust panes lists the panes".to_owned()));
    }

    /// `tapust back` typed in a pane in tmux asks for the program of that
    /// pane, which leads its session: the shell, not tapust back itself.
    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs /bin/sh")]
    fn back_in_a_pane_asks_for_its_own() {
        // Short, for a socket path the kernel takes.
        let dir = sockets_dir("back-pane");
        let runtime = dir.join("run");
        std::fs::create_dir_all(runtime.join("tapust")).unwrap();
        let exe = std::env::current_exe().expect("the test binary");
        let line = format!(
            "read go; '{}' --exact handoff::tests::back_in_a_pane --ignored --nocapture --test-threads=1; echo done $?",
            exe.display()
        );
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(line).env("XDG_RUNTIME_DIR", &runtime).env_remove(control::ENV);
        let pty = Pty::spawn_command(command, 80, 24, (8, 16), Path::new("/")).unwrap();
        let io = PaneIo::start(pty, term::Terminal::new(80, 24, 1000), || {}).unwrap();
        let (asked, asks) = std::sync::mpsc::channel();
        let origin = runtime.join("tapust/o.sock");
        control::bind(&origin, Backs(Mutex::new(asked))).unwrap();
        control::bind(&runtime.join("tapust/r.sock"), Relays { pid: io.pty.pid(), origin }).unwrap();
        io.shared.write(b"go\r");
        wait_for_text(&io.shared, "done 0");
        assert_eq!(asks.try_recv(), Ok(io.pty.pid()));
    }

    /// `tapust back` as the test above runs it in its pane.
    #[test]
    #[ignore = "back_in_a_pane_asks_for_its_own runs it in a pane"]
    fn back_in_a_pane() {
        back(None).expect("tapust back");
    }

    /// tapust has tmux run itself as the relay.
    #[test]
    fn the_relay_is_tapust_itself() {
        let exe = std::env::current_exe().unwrap().into_os_string();
        assert_eq!(relay_command(42).unwrap(), [exe, "relay".into(), "42".into()]);
    }

    /// tmux with a server of the test's own at `socket`, which it ends when
    /// dropped. TMUX is left out, so that the tmux the tests may run in is
    /// never asked.
    pub(crate) struct Tmux {
        socket: PathBuf,
    }

    impl Tmux {
        /// Starts a server of no sessions at `socket`, which reads no
        /// configuration and stays until dropped.
        pub(crate) fn server(socket: PathBuf) -> Tmux {
            let tmux = Tmux { socket };
            assert!(tmux.run(&["start-server", ";", "set-option", "-g", "exit-empty", "off"]), "tmux started");
            tmux
        }

        /// Starts a session `t` of one pane, which runs `tapust relay pid`
        /// with the sockets in `runtime`.
        fn relaying(socket: PathBuf, runtime: &Path, pid: u32) -> Tmux {
            let tmux = Tmux { socket };
            let mut command = tmux.command();
            command.env("XDG_RUNTIME_DIR", runtime).env_remove(control::ENV);
            command.args(["new-session", "-d", "-s", "t", "-x", "100", "-y", "30", "--"]).args(test_relay(pid));
            assert!(command.status().expect("tmux runs").success(), "tmux started");
            tmux
        }

        fn command(&self) -> Command {
            let mut command = Command::new("tmux");
            command.env_remove("TMUX").env_remove("TMUX_PANE").arg("-S").arg(&self.socket).args(["-f", "/dev/null"]);
            command
        }

        pub(crate) fn run(&self, args: &[&str]) -> bool {
            self.command().args(args).output().expect("tmux runs").status.success()
        }

        /// What the pane of its one session shows.
        pub(crate) fn screen(&self) -> String {
            let shown = self.command().args(["capture-pane", "-p"]).output().expect("tmux runs");
            String::from_utf8_lossy(&shown.stdout).into_owned()
        }

        fn wait_for(&self, text: &str) {
            wait_until(&format!("{text:?} in tmux"), || self.screen().contains(text));
        }
    }

    impl Drop for Tmux {
        fn drop(&mut self) {
            let _ = self.command().arg("kill-server").output();
        }
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "{what} did not come in 10 s");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// `tapust relay` as the tmux tests run it in their panes.
    #[test]
    #[ignore = "the tmux tests run it in a pane"]
    fn relay_in_a_tmux_pane() {
        let pid = std::env::var("TAPUST_TEST_RELAY").expect("the pid to relay").parse().expect("a pid");
        relay_pane(pid).expect("tapust relay");
    }

    /// A pane goes on in a tmux pane with its screen: what is typed there
    /// reaches its program, and so does the pane's new size. Another process
    /// takes it from there; back in tmux, its program ends, and so does
    /// `tapust relay`.
    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs tmux and /bin/sh")]
    fn a_pane_goes_on_in_tmux() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-handoff/tmux");
        let _ = std::fs::remove_dir_all(&dir);
        let runtime = dir.join("run");
        std::fs::create_dir_all(runtime.join("tapust")).unwrap();
        let pty = Pty::spawn_command(Command::new("/bin/sh"), 80, 24, (8, 16), Path::new("/")).unwrap();
        let io = PaneIo::start(pty, term::Terminal::new(80, 24, 1000), || {}).unwrap();
        let (pid, shared) = (io.pty.pid(), io.shared.clone());
        let holder = OnePane(Arc::new(Mutex::new(Some(io))));
        control::bind(&runtime.join("tapust/holder.sock"), holder.clone()).unwrap();
        shared.write(b"for i in $(seq 30); do echo line $i of the pane; done\r");
        wait_for_text(&shared, "line 30 of the pane");

        let tmux = Tmux::relaying(dir.join("tmux.sock"), &runtime, pid);
        tmux.wait_for("line 30 of the pane");
        wait_until("the holder letting the pane go", || holder.0.lock().is_none());
        tmux.run(&["send-keys", "-t", "t", "echo typed $$", "Enter"]);
        tmux.wait_for(&format!("typed {pid}"));
        assert!(tmux.run(&["resize-window", "-t", "t", "-x", "90", "-y", "25"]));
        tmux.run(&["send-keys", "-t", "t", "stty size", "Enter"]);
        tmux.wait_for("25 90");
        let relays: Vec<PathBuf> =
            client::sockets_in(&runtime.join("tapust")).into_iter().filter(|s| !s.ends_with("holder.sock")).collect();
        let [relay] = relays.as_slice() else { panic!("one relay listens: {relays:?}") };
        let listed: Vec<_> = client::panes(relay).unwrap().into_iter().map(|p| (p.pid, p.cols, p.rows, p.name)).collect();
        assert_eq!(listed, [(pid, 90, 25, "sh".to_owned())]);

        // Another process takes the pane from tmux, and tapust relay ends.
        let (handoff, taking) = client::take(relay, pid).unwrap();
        let pty = Pty::adopt(handoff.master).unwrap();
        assert_eq!(pty.pid(), pid);
        let taken = taking.confirm().unwrap();
        // SAFETY: a pidfd of the program, readable once it ended.
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) } as libc::c_int;
        assert!(pidfd >= 0, "the program runs");
        // SAFETY: the new pidfd, owned from here on.
        let pidfd = unsafe { OwnedFd::from_raw_fd(pidfd) };
        assert_eq!((handoff.cols, handoff.rows), (90, 25));
        let mut terminal = term::Terminal::new(handoff.cols, handoff.rows, 1000);
        terminal.feed(&handoff.replay);
        assert!(contains(&terminal.replay(), &format!("typed {pid}")), "the screen in tmux comes along");
        let mut io = PaneIo::start(pty, terminal, || {}).unwrap();
        taken.started();
        io.pty.hold();
        wait_until("tmux ending", || !tmux.run(&["has-session"]));
        assert!(!relay.exists(), "tapust relay removed its socket");
        io.shared.write(&handoff.pending);
        io.shared.write(b"echo back $$\r");
        wait_for_text(&io.shared, &format!("back {pid}"));

        // Back in tmux, its program ends, and so does tapust relay.
        *holder.0.lock() = Some(io);
        let tmux = Tmux::relaying(dir.join("tmux2.sock"), &runtime, pid);
        tmux.wait_for(&format!("back {pid}"));
        tmux.run(&["send-keys", "-t", "t", "exit", "Enter"]);
        let mut ended = libc::pollfd { fd: pidfd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one pollfd of the pidfd above.
        assert_eq!(unsafe { libc::poll(&mut ended, 1, 10_000) }, 1, "the program ended");
        wait_until("tmux ending", || !tmux.run(&["has-session"]));
    }
}
