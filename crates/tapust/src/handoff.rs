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
//! On Windows the tmux is WSL's, and the relay a Windows program that the
//! tmux pane starts through WSL's interop.

use std::borrow::Borrow;
use std::ffi::OsString;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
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

/// tmux as tapust runs it in the pane running `pid`, as if it had been
/// started there: in a new session, whose pane relays the pane's program.
#[cfg(unix)]
pub fn tmux_command(pid: u32) -> std::io::Result<Vec<OsString>> {
    let mut argv: Vec<OsString> = vec!["tmux".into(), "new-session".into()];
    // The relay finds the program where this process has its socket,
    // whatever the server's environment.
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        let mut set = OsString::from("XDG_RUNTIME_DIR=");
        set.push(dir);
        argv.extend(["-e".into(), set]);
    }
    argv.push("--".into());
    argv.extend(relay_command(pid)?);
    Ok(argv)
}

/// tmux as tapust runs it in the pane running `pid`, as if it had been
/// started there: WSL's, in a new session, whose pane relays the pane's
/// program. Its server runs in a wsl.exe of tapust's own.
#[cfg(windows)]
pub fn tmux_command(pid: u32) -> std::io::Result<Vec<OsString>> {
    sys::start_tmux_server()?;
    let mut argv: Vec<OsString> = ["wsl.exe", "-e", "sh", "-c", sys::TMUX_CLIENT, "tapust"].map(OsString::from).to_vec();
    argv.extend(relay_command(pid)?);
    Ok(argv)
}

/// The command that relays the pane running `pid` to the terminal it runs
/// in, which tapust has tmux run in the session it makes for the pane.
pub fn relay_command(pid: u32) -> std::io::Result<Vec<OsString>> {
    #[cfg(test)]
    if let Some(command) = tests::relay_by_test(pid) {
        return Ok(command);
    }
    Ok(sys::command_of(&std::env::current_exe()?, &["relay".into(), pid.to_string().into()]))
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
    let dir = client::dir()?;
    let pid = match pid {
        Some(pid) => pid,
        None => own_pane(&dir)?,
    };
    client::tmux(&holder_of(&dir, pid)?, pid)
}

/// Takes the program `pid`, or else the program of the pane this runs in,
/// back from tmux to the tapust it moved from, or, if that is gone, to the
/// tapust of the pane this runs in: once this returns, the program runs in
/// a pane of tapust.
pub fn back(pid: Option<u32>) -> Result<(), String> {
    let dir = client::dir()?;
    let pid = match pid {
        Some(pid) => pid,
        None => own_pane(&dir)?,
    };
    let here = std::env::var_os(control::ENV).map(PathBuf::from);
    back_in(&dir, pid, here.as_deref())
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
#[cfg(unix)]
fn own_pane(_: &Path) -> Result<u32, String> {
    // SAFETY: asks for this process's session.
    let leader = unsafe { libc::getsid(0) };
    u32::try_from(leader).map_err(|_| format!("cannot find the pane this runs in: {}", std::io::Error::last_os_error()))
}

/// The program of the pane this runs in: Windows has no sessions to lead,
/// so it is the process attached to the console this runs in that a
/// process whose socket is in `dir` holds as a pane's program. A program
/// that a shell of WSL starts has the console of the wsl.exe the shell
/// runs in.
#[cfg(windows)]
fn own_pane(dir: &Path) -> Result<u32, String> {
    let pane = sys::console_processes().into_iter().find(|&pid| holder_of(dir, pid).is_ok());
    pane.ok_or_else(|| "cannot find the pane this runs in: no pane runs a process of this console".to_owned())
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
    let (cols, rows, cell) = sys::size().map_err(|err| format!("tapust relay runs in a terminal: {err}"))?;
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
    let mut out = sys::stdout().map_err(fail)?;
    let relay = Relay { term, out: out.try_clone().map_err(fail)? };
    let raw = sys::Raw::enter().map_err(fail)?;
    let (events, heard) = mpsc::channel();
    let holding = Arc::new(Holding { pane: Mutex::new(None), events, origin: socket.to_owned() });
    control::listen_threaded(Holder(holding.clone()))?;
    let _listening = Listening;
    sys::hear_signals(holding.events.clone()).map_err(fail)?;
    let taken = taking.confirm()?;
    // Until the relay tells the holder that the pane runs here, a failure
    // leaves it to the holder, which kept its copy of the PTY.
    out.write_all(&screen).map_err(fail)?;
    let io = PaneIo::start(pty, relay, holding.notify()).map_err(fail)?;
    io.shared.write(&handoff.pending);
    *holding.pane.lock() = Some(io);
    let input = holding.clone();
    std::thread::Builder::new().name("input".into()).spawn(move || sys::relay_input(&input)).map_err(fail)?;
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
                if let (Some(io), Ok((cols, rows, cell))) = (&*holding.pane.lock(), sys::size()) {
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

#[cfg(unix)]
mod sys {
    use std::ffi::OsString;
    use std::fs::File;
    use std::io::Read;
    use std::os::fd::{AsFd, FromRawFd};
    use std::path::Path;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::mpsc;

    use super::{Event, Holding};

    /// The command that runs `exe` with `args` in a tmux pane.
    pub(super) fn command_of(exe: &Path, args: &[OsString]) -> Vec<OsString> {
        let mut argv = vec![exe.as_os_str().to_owned()];
        argv.extend(args.iter().cloned());
        argv
    }

    /// The terminal here, which the program's output goes to as it is.
    pub(super) fn stdout() -> std::io::Result<File> {
        Ok(File::from(std::io::stdout().as_fd().try_clone_to_owned()?))
    }

    /// Writes what is typed here to the program, until the terminal here is
    /// gone or another process took the pane.
    pub(super) fn relay_input(holding: &Holding) {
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
    pub(super) fn size() -> std::io::Result<(u16, u16, (u32, u32))> {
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
    pub(super) struct Raw(libc::termios);

    impl Raw {
        pub(super) fn enter() -> std::io::Result<Raw> {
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
    pub(super) fn hear_signals(events: mpsc::Sender<Event>) -> std::io::Result<()> {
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
}

#[cfg(windows)]
mod sys {
    use std::ffi::OsString;
    use std::fs::File;
    use std::io;
    use std::os::windows::io::{AsHandle, AsRawHandle};
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::{OnceLock, mpsc};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, CTRL_C_EVENT, DISABLE_NEWLINE_AUTO_RETURN, ENABLE_PROCESSED_OUTPUT,
        ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, ENABLE_WINDOW_INPUT, GetConsoleMode,
        GetConsoleOutputCP, GetConsoleProcessList, GetConsoleScreenBufferInfo, INPUT_RECORD, KEY_EVENT, ReadConsoleInputW,
        SetConsoleCtrlHandler, SetConsoleMode, SetConsoleOutputCP, WINDOW_BUFFER_SIZE_EVENT,
    };
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    use super::{Event, Holding};

    /// The command, in a tmux pane of WSL, that runs the Windows program
    /// `exe` with `args` attached to the pane's console. interop gives a
    /// console to the programs it starts, but a GUI program such as tapust
    /// does not take it, and the console of its parent is not the pane's:
    /// cmd.exe takes it, and tapust attaches to cmd.exe's console. cmd.exe
    /// starts in the program's directory, as it cannot in one of WSL.
    pub(super) fn command_of(exe: &Path, args: &[OsString]) -> Vec<OsString> {
        let script = r#"cd "$(dirname "$(wslpath -u "$1")")" 2>/dev/null; exec cmd.exe /d /c start "" /b /wait "$@""#;
        let mut argv: Vec<OsString> = ["sh", "-c", script, "tapust"].map(OsString::from).to_vec();
        argv.push(exe.as_os_str().to_owned());
        argv.extend(args.iter().cloned());
        argv
    }

    /// The tmux client in WSL, which waits up to 10 s for the server that
    /// `start_tmux_server` starts, never starts one itself, and runs its
    /// arguments in a new session. A server run in the foreground starts
    /// with exit-empty off, which goes back to tmux's default once the
    /// session is there: the server ends with its last session.
    pub(super) const TMUX_CLIENT: &str = r#"i=0; until tmux -N start-server 2>/dev/null; do i=$((i+1)); [ "$i" -ge 200 ] && break; sleep 0.05; done; exec tmux -N new-session -- "$@" \; set-option -gu exit-empty"#;

    /// Has tmux run its server in a wsl.exe of tapust's own, without a
    /// window, unless one runs: the programs that a tmux pane starts
    /// through interop live only as long as the wsl.exe that started the
    /// server, and a client in a pane goes when tmux detaches there.
    /// Without a terminal, this wsl.exe goes at once if a server runs: as a
    /// client, it has none to start a session in.
    pub(super) fn start_tmux_server() -> io::Result<()> {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("wsl.exe");
        command.args(["-e", "tmux", "-D"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        command.creation_flags(CREATE_NO_WINDOW).spawn().map(drop)
    }

    /// The processes attached to the console this runs in, but this one.
    pub(super) fn console_processes() -> Vec<u32> {
        let mut pids = vec![0u32; 64];
        // SAFETY: a buffer of its length.
        let n = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) } as usize;
        pids.truncate(n.min(pids.len()));
        let me = std::process::id();
        pids.retain(|&pid| pid != me);
        pids
    }

    /// The console here, which tapust attaches to as it starts.
    fn input() -> HANDLE {
        std::io::stdin().as_raw_handle() as HANDLE
    }

    fn output() -> HANDLE {
        std::io::stdout().as_raw_handle() as HANDLE
    }

    /// The console here, which the program's output goes to as it is.
    pub(super) fn stdout() -> io::Result<File> {
        Ok(File::from(std::io::stdout().as_handle().try_clone_to_owned()?))
    }

    /// The size of the console here: its cells, without the pixels of a
    /// cell, which Windows does not tell.
    pub(super) fn size() -> io::Result<(u16, u16, (u32, u32))> {
        // SAFETY: plain data, which the call fills.
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: the console's output, and the data to fill.
        if unsafe { GetConsoleScreenBufferInfo(output(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let window = info.srWindow;
        let cells = |from: i16, to: i16| u16::try_from(i32::from(to) - i32::from(from) + 1).unwrap_or(1).max(1);
        Ok((cells(window.Left, window.Right), cells(window.Top, window.Bottom), (0, 0)))
    }

    /// The console here in raw mode until dropped: keys come as a terminal
    /// sends them, and the program's output, UTF-8, goes out as it is.
    pub(super) struct Raw {
        input: u32,
        output: u32,
        code_page: u32,
    }

    impl Raw {
        pub(super) fn enter() -> io::Result<Raw> {
            let (mut input_mode, mut output_mode) = (0, 0);
            // SAFETY: the console's handles, and the modes to fill.
            let got = unsafe { GetConsoleMode(input(), &mut input_mode) != 0 && GetConsoleMode(output(), &mut output_mode) != 0 };
            if !got {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: asks for the console's code page.
            let raw = Raw { input: input_mode, output: output_mode, code_page: unsafe { GetConsoleOutputCP() } };
            let output_mode = ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN;
            // SAFETY: the console's handles and the modes to set, which `raw`
            // sets back as it is dropped.
            let set = unsafe {
                SetConsoleMode(input(), ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_WINDOW_INPUT) != 0
                    && SetConsoleMode(output(), output_mode) != 0
                    && SetConsoleOutputCP(65001) != 0
            };
            if !set {
                return Err(io::Error::last_os_error());
            }
            Ok(raw)
        }
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            // SAFETY: the modes saved from the same console.
            unsafe {
                SetConsoleMode(input(), self.input);
                SetConsoleMode(output(), self.output);
                SetConsoleOutputCP(self.code_page);
            }
        }
    }

    /// Writes what is typed here to the program, until the console here is
    /// gone or another process took the pane, and tells of the console's
    /// new sizes, which come with its input.
    pub(super) fn relay_input(holding: &Holding) {
        // SAFETY: plain data, which the reads fill.
        let mut records: [INPUT_RECORD; 64] = unsafe { std::mem::zeroed() };
        let mut high = None;
        loop {
            let mut n = 0u32;
            // SAFETY: the console's input, and room for 64 records.
            if unsafe { ReadConsoleInputW(input(), records.as_mut_ptr(), 64, &mut n) } == 0 {
                break;
            }
            let mut bytes = Vec::new();
            for record in &records[..n as usize] {
                match u32::from(record.EventType) {
                    KEY_EVENT => {
                        // SAFETY: a key's record, whose character is UTF-16.
                        let (key, unit) = unsafe { (record.Event.KeyEvent, record.Event.KeyEvent.uChar.UnicodeChar) };
                        if key.bKeyDown != 0 && unit != 0 {
                            for _ in 0..key.wRepeatCount.max(1) {
                                push_unit(&mut bytes, &mut high, unit);
                            }
                        }
                    }
                    WINDOW_BUFFER_SIZE_EVENT => {
                        let _ = holding.events.send(Event::Resized);
                    }
                    _ => {}
                }
            }
            if bytes.is_empty() {
                continue;
            }
            match &*holding.pane.lock() {
                Some(io) => io.shared.write(&bytes),
                None => return,
            }
        }
        let _ = holding.events.send(Event::Closed);
    }

    /// Adds a UTF-16 unit as UTF-8, keeping a high surrogate for the low one.
    fn push_unit(bytes: &mut Vec<u8>, high: &mut Option<u16>, unit: u16) {
        let units = match (high.take(), unit) {
            (_, 0xD800..=0xDBFF) => {
                *high = Some(unit);
                return;
            }
            (Some(first), 0xDC00..=0xDFFF) => vec![first, unit],
            (_, unit) => vec![unit],
        };
        for c in char::decode_utf16(units) {
            let mut utf8 = [0; 4];
            bytes.extend_from_slice(c.unwrap_or(char::REPLACEMENT_CHARACTER).encode_utf8(&mut utf8).as_bytes());
        }
    }

    /// Where the console's handler tells that the console goes.
    static CLOSED: OnceLock<mpsc::Sender<Event>> = OnceLock::new();

    unsafe extern "system" fn on_control(kind: u32) -> i32 {
        // Ctrl+C comes as a key, for the program.
        if kind == CTRL_C_EVENT {
            return 1;
        }
        if let Some(events) = CLOSED.get() {
            let _ = events.send(Event::Closed);
        }
        // Windows ends the process once this returns: the relay ends first.
        std::thread::sleep(Duration::from_secs(5));
        1
    }

    /// Tells `events` when the console here goes, or the relay is asked to
    /// stop.
    pub(super) fn hear_signals(events: mpsc::Sender<Event>) -> io::Result<()> {
        let _ = CLOSED.set(events);
        // SAFETY: a handler that only sends on a channel and waits.
        if unsafe { SetConsoleCtrlHandler(Some(on_control), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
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

    /// A fresh directory for a test's sockets.
    #[cfg(unix)]
    fn sockets_dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-handoff").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Where a test's pipes go, which no other test run has.
    #[cfg(windows)]
    fn sockets_dir(name: &str) -> PathBuf {
        PathBuf::from(format!(r"\\.\pipe\tapust-test-{}\handoff\{name}", std::process::id()))
    }

    /// Where the processes a test starts find the sockets, as tapust's own
    /// do: $XDG_RUNTIME_DIR/tapust, in a runtime directory of the test's
    /// own, or on Windows the pipes the test names for them.
    fn runtime_sockets(name: &str) -> PathBuf {
        let sockets = sockets_dir(name);
        #[cfg(unix)]
        let sockets = sockets.join("run/tapust");
        #[cfg(unix)]
        std::fs::create_dir_all(&sockets).unwrap();
        sockets
    }

    /// The panes of every socket come in the order of their pids, and a
    /// socket nobody listens at is passed over.
    #[test]
    fn panes_are_listed() {
        let dir = sockets_dir("list");
        crate::control::bind(&dir.join("1.sock"), Fixed(vec![pane(300, "vim", "notes.md"), pane(7, "fish", "")])).unwrap();
        crate::control::bind(&dir.join("2.sock"), Fixed(vec![pane(42, "htop", "a % b")])).unwrap();
        // A pipe exists only while it is listened at, among pipes only.
        #[cfg(unix)]
        {
            drop(std::os::unix::net::UnixListener::bind(dir.join("3.sock")).unwrap());
            std::fs::write(dir.join("notes.txt"), "not a socket").unwrap();
        }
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

    /// The test that the test binary runs as `tapust relay`.
    const RELAY_TEST: [&str; 5] = ["--exact", "handoff::tests::relay_in_a_tmux_pane", "--ignored", "--nocapture", "--test-threads=1"];

    /// `tapust relay pid` as the test binary runs it.
    #[cfg(unix)]
    fn test_relay(pid: u32) -> Vec<OsString> {
        let exe = std::env::current_exe().expect("the test binary");
        let mut command = vec!["env".into(), format!("TAPUST_TEST_RELAY={pid}").into(), exe.into_os_string()];
        command.extend(RELAY_TEST.map(OsString::from));
        command
    }

    /// `tapust relay pid` as the test binary runs it in a tmux pane of WSL,
    /// finding the sockets where this process does.
    #[cfg(windows)]
    fn test_relay(pid: u32) -> Vec<OsString> {
        test_relay_in(&client::dir().expect("the pipes"), pid)
    }

    /// `tapust relay pid` as the test binary runs it in a tmux pane of WSL,
    /// finding the sockets in `sockets`: WSL passes the variables that
    /// WSLENV names on to the Windows programs it starts.
    #[cfg(windows)]
    fn test_relay_in(sockets: &Path, pid: u32) -> Vec<OsString> {
        let exe = std::env::current_exe().expect("the test binary");
        let mut pipes = OsString::from(format!("{}=", control::TEST_PIPES));
        pipes.push(sockets);
        let wslenv = format!("WSLENV=TAPUST_TEST_RELAY:{}", control::TEST_PIPES);
        let mut command: Vec<OsString> = vec!["env".into(), format!("TAPUST_TEST_RELAY={pid}").into(), pipes, wslenv.into()];
        command.extend(sys::command_of(&exe, &RELAY_TEST.map(OsString::from)));
        command
    }

    /// The shells in which a test types tapust's commands: on Windows,
    /// cmd.exe, and a shell of WSL, which starts Windows programs through
    /// its interop.
    #[derive(Clone, Copy, Debug)]
    enum Shell {
        #[cfg(unix)]
        Sh,
        #[cfg(windows)]
        Cmd,
        #[cfg(windows)]
        Wsl,
    }

    #[cfg(unix)]
    const SHELLS: [Shell; 1] = [Shell::Sh];
    #[cfg(windows)]
    const SHELLS: [Shell; 2] = [Shell::Cmd, Shell::Wsl];

    /// A pane whose `shell` runs the ignored test `test` of this binary
    /// once it reads a line, as tapust in a pane of tapust that finds the
    /// sockets in `sockets`, then says `done` and how the test ended.
    fn pane_running(shell: Shell, test: &str, sockets: &Path) -> PaneIo<term::Terminal> {
        let exe = std::env::current_exe().expect("the test binary");
        let args = format!("--exact {test} --ignored --nocapture --test-threads=1");
        let pty = match shell {
            #[cfg(unix)]
            Shell::Sh => {
                let line = format!("read go; '{}' {args}; echo done $?", exe.display());
                let mut command = Command::new("/bin/sh");
                let runtime = sockets.parent().expect("$XDG_RUNTIME_DIR/tapust");
                command.arg("-c").arg(line).env("XDG_RUNTIME_DIR", runtime).env_remove(control::ENV);
                Pty::spawn_command(command, 80, 24, (8, 16), Path::new("/"))
            }
            // cmd.exe waits for the test binary, which has no console of its
            // own, as for tapust.
            #[cfg(windows)]
            Shell::Cmd => {
                let line = format!(
                    r#"cmd.exe /d /v:on /s /c "set "{}={}"& set "{}="& set /p go=& start "" /b /wait "{}" {args}& echo done !errorlevel!""#,
                    control::TEST_PIPES,
                    sockets.display(),
                    control::ENV,
                    exe.display()
                );
                Pty::spawn_line(&line, 80, 24, Path::new(r"C:\"))
            }
            #[cfg(windows)]
            Shell::Wsl => {
                let script = format!(r#"read go; "$(wslpath -u "$0")" {args}; echo done $?"#);
                let mut pipes = OsString::from(format!("{}=", control::TEST_PIPES));
                pipes.push(sockets);
                let wslenv = format!("WSLENV={}", control::TEST_PIPES);
                let argv: Vec<OsString> = vec![
                    "wsl.exe".into(),
                    "-e".into(),
                    "env".into(),
                    pipes,
                    wslenv.into(),
                    "sh".into(),
                    "-c".into(),
                    script.into(),
                    exe.into_os_string(),
                ];
                Pty::spawn(crate::pty::Program::Argv(argv), true, 80, 24, (8, 16), Path::new(r"C:\"))
            }
        };
        PaneIo::start(pty.expect("the shell runs"), term::Terminal::new(80, 24, 1000), || {}).unwrap()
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
    /// program runs it: the shell, not tapust take itself.
    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs a shell")]
    fn take_in_a_pane_asks_for_its_own() {
        for (i, shell) in SHELLS.into_iter().enumerate() {
            let sockets = runtime_sockets(&format!("take{i}"));
            let io = pane_running(shell, "handoff::tests::take_in_a_pane", &sockets);
            let (asked, asks) = std::sync::mpsc::channel();
            control::bind(&sockets.join("holder.sock"), Takes { pid: io.pty.pid(), asked: Mutex::new(asked) }).unwrap();
            io.shared.write(b"go\r");
            wait_for_text(&io.shared, "done 0");
            assert_eq!(asks.try_recv(), Ok(io.pty.pid()), "in {shell:?}");
        }
    }

    /// `tapust take` as the test above runs it in its pane.
    #[test]
    #[ignore = "take_in_a_pane_asks_for_its_own runs it in a pane"]
    fn take_in_a_pane() {
        // As tapust does, which Windows starts without a console.
        #[cfg(windows)]
        crate::console::attach();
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
    /// pane, which runs it: the shell, not tapust back itself.
    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs a shell")]
    fn back_in_a_pane_asks_for_its_own() {
        for (i, shell) in SHELLS.into_iter().enumerate() {
            // Short, for a socket path the kernel takes.
            let sockets = runtime_sockets(&format!("back-pane{i}"));
            let io = pane_running(shell, "handoff::tests::back_in_a_pane", &sockets);
            let (asked, asks) = std::sync::mpsc::channel();
            let origin = sockets.join("o.sock");
            control::bind(&origin, Backs(Mutex::new(asked))).unwrap();
            control::bind(&sockets.join("r.sock"), Relays { pid: io.pty.pid(), origin }).unwrap();
            io.shared.write(b"go\r");
            wait_for_text(&io.shared, "done 0");
            assert_eq!(asks.try_recv(), Ok(io.pty.pid()), "in {shell:?}");
        }
    }

    /// `tapust back` as the test above runs it in its pane.
    #[test]
    #[ignore = "back_in_a_pane_asks_for_its_own runs it in a pane"]
    fn back_in_a_pane() {
        // As tapust does, which Windows starts without a console.
        #[cfg(windows)]
        crate::console::attach();
        back(None).expect("tapust back");
    }

    /// tapust has tmux run itself as the relay.
    #[test]
    fn the_relay_is_tapust_itself() {
        let exe = std::env::current_exe().unwrap().into_os_string();
        let command = relay_command(42).unwrap();
        assert_eq!(command[command.len() - 3..], [exe, "relay".into(), "42".into()]);
        #[cfg(unix)]
        assert_eq!(command.len(), 3);
    }

    /// tmux with a server of the test's own at `socket`, which it ends when
    /// dropped. TMUX is left out, so that the tmux the tests may run in is
    /// never asked.
    pub(crate) struct Tmux {
        socket: PathBuf,
        /// The wsl.exe that runs the server in the foreground, as tapust's
        /// does, if the test started the server.
        #[cfg(windows)]
        server: Option<std::process::Child>,
    }

    impl Tmux {
        /// Starts a server of no sessions at `socket`, which reads no
        /// configuration and stays until dropped.
        #[cfg(unix)]
        pub(crate) fn server(socket: PathBuf) -> Tmux {
            let tmux = Tmux { socket };
            assert!(tmux.run(&["start-server", ";", "set-option", "-g", "exit-empty", "off"]), "tmux started");
            tmux
        }

        /// Starts a session `t` of one pane, which runs `tapust relay pid`
        /// with the sockets in `sockets`.
        fn relaying(socket: PathBuf, sockets: &Path, pid: u32) -> Tmux {
            #[cfg(unix)]
            let tmux = Tmux { socket };
            #[cfg(windows)]
            let tmux = Tmux::in_wsl(socket);
            let mut command = tmux.command();
            #[cfg(unix)]
            command.env("XDG_RUNTIME_DIR", sockets.parent().expect("$XDG_RUNTIME_DIR/tapust")).env_remove(control::ENV);
            #[cfg(unix)]
            command.args(["new-session", "-d", "-s", "t", "-x", "100", "-y", "30", "--"]).args(test_relay(pid));
            #[cfg(windows)]
            command.args(["-N", "new-session", "-d", "-s", "t", "-x", "100", "-y", "30", "--"]).args(test_relay_in(sockets, pid));
            assert!(command.status().expect("tmux runs").success(), "tmux started");
            tmux
        }

        /// The server of WSL's tmux at `socket`, which another started, and
        /// which ends when dropped.
        #[cfg(windows)]
        pub(crate) fn at(socket: PathBuf) -> Tmux {
            Tmux { socket, server: None }
        }

        /// A server of WSL's tmux at `socket`, which runs in a wsl.exe of its
        /// own without a window, reads no configuration, and stays until
        /// dropped: a server in the foreground keeps no exit-empty.
        #[cfg(windows)]
        fn in_wsl(socket: PathBuf) -> Tmux {
            use std::os::windows::process::CommandExt;
            use std::process::Stdio;
            let mut command = Command::new("wsl.exe");
            command.args(["-e", "tmux", "-S"]).arg(&socket).args(["-f", "/dev/null", "-D"]);
            command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
            let tmux = Tmux { socket, server: Some(command.spawn().expect("wsl.exe runs")) };
            // WSL may take its time to start.
            let deadline = Instant::now() + Duration::from_secs(30);
            while !tmux.run(&["-N", "start-server"]) {
                assert!(Instant::now() < deadline, "tmux's server did not start in 30 s");
                std::thread::sleep(Duration::from_millis(50));
            }
            tmux
        }

        fn command(&self) -> Command {
            #[cfg(unix)]
            let mut command = Command::new("tmux");
            #[cfg(windows)]
            let mut command = {
                use std::os::windows::process::CommandExt;
                let mut command = Command::new("wsl.exe");
                command.args(["-e", "tmux"]).creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
                command
            };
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
            #[cfg(windows)]
            if let Some(server) = &mut self.server {
                let _ = server.kill();
                let _ = server.wait();
            }
        }
    }

    /// tapust take turns the pane into a client of tmux in WSL, which shows
    /// the program moved there; detached, the client goes, while the program
    /// stays in tmux.
    #[cfg(windows)]
    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs WSL's tmux and PowerShell")]
    fn the_pane_turns_into_a_tmux_client() {
        // tmux in WSL finds its server under TMUX_TMPDIR, which WSL passes on
        // from the test run with a directory of its own.
        let tmpdir = format!("/tmp/tapust-test-{}-client", std::process::id());
        assert!(Command::new("wsl.exe").args(["-e", "mkdir", "-p", &tmpdir]).status().expect("wsl.exe runs").success());
        let ran = Command::new(std::env::current_exe().expect("the test binary"))
            .args(["--exact", "handoff::tests::pane_turned_into_a_tmux_client", "--ignored", "--nocapture", "--test-threads=1"])
            .env("TMUX_TMPDIR", &tmpdir)
            .env("WSLENV", "TMUX_TMPDIR")
            .env(control::TEST_PIPES, sockets_dir("client"))
            .output()
            .expect("the test runs");
        let said = format!("{}{}", String::from_utf8_lossy(&ran.stdout), String::from_utf8_lossy(&ran.stderr));
        assert!(ran.status.success(), "{said}");
    }

    /// The test above, with tmux's server under TMUX_TMPDIR.
    #[cfg(windows)]
    #[test]
    #[ignore = "the_pane_turns_into_a_tmux_client runs it with a tmux of its own"]
    fn pane_turned_into_a_tmux_client() {
        let tmpdir = std::env::var("TMUX_TMPDIR").expect("the test's tmux directory");
        let uid = Command::new("wsl.exe").args(["-e", "id", "-u"]).output().expect("wsl.exe runs");
        let uid = String::from_utf8_lossy(&uid.stdout).trim().to_owned();
        // What tapust's tmux finds without -S, named for the test's own.
        let tmux = Tmux::at(PathBuf::from(format!("{tmpdir}/tmux-{uid}/default")));
        let sockets = client::dir().expect("the pipes");
        let io = PaneIo::start(typed::shell(), term::Terminal::new(80, 24, 1000), || {}).unwrap();
        let (pid, shared) = (io.pty.pid(), io.shared.clone());
        let program = Watch::new(pid);
        let holder = OnePane(Arc::new(Mutex::new(Some(io))));
        control::bind(&sockets.join("holder.sock"), holder.clone()).unwrap();
        shared.write(format!("{}\r", typed::LINES).as_bytes());
        wait_for_text(&shared, "line 30 of the pane");

        // The pane runs tmux as the window has it run there.
        RELAY_BY_TEST.store(RELAY, Ordering::Relaxed);
        let argv = tmux_command(pid).expect("tmux's command");
        let pty = Pty::spawn(crate::pty::Program::Argv(argv), true, 100, 30, (8, 16), Path::new(r"C:\")).unwrap();
        let pane = PaneIo::start(pty, term::Terminal::new(100, 30, 1000), || {}).unwrap();
        let client = Watch::new(pane.pty.pid());
        // WSL may take its time to start.
        let deadline = Instant::now() + Duration::from_secs(30);
        while !contains(&pane.shared.term.lock().replay(), "line 30 of the pane") {
            assert!(Instant::now() < deadline, "the program's screen did not come into the pane in 30 s");
            std::thread::sleep(Duration::from_millis(20));
        }
        wait_until("the holder letting the pane go", || holder.0.lock().is_none());
        pane.shared.write(format!("{}\r", typed::pid_after("typed")).as_bytes());
        wait_for_text(&pane.shared, &format!("typed {pid}"));

        // Detached, the client goes, and the program stays in tmux.
        assert!(tmux.run(&["detach-client"]), "tmux detached the client");
        assert!(client.ended_within(Duration::from_secs(10)), "the client went");
        assert!(!program.ended_within(Duration::from_secs(1)), "the program ended with the client");
        assert!(tmux.run(&["send-keys", &typed::pid_after("after"), "Enter"]));
        tmux.wait_for(&format!("after {pid}"));
        drop(tmux);
        assert!(program.ended_within(Duration::from_secs(10)), "the program ended with tmux's server");
    }

    /// The socket of a tmux server of the test `test`'s own.
    #[cfg(unix)]
    fn tmux_socket(test: &str, name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-handoff").join(test).join(format!("{name}.sock"))
    }

    /// The socket of a tmux server of the test `test`'s own, in WSL.
    #[cfg(windows)]
    fn tmux_socket(test: &str, name: &str) -> PathBuf {
        PathBuf::from(format!("/tmp/tapust-test-{}-{test}-{name}.sock", std::process::id()))
    }

    /// The program `pid`, watched to tell when it ended.
    #[cfg(unix)]
    struct Watch(std::os::fd::OwnedFd);

    #[cfg(unix)]
    impl Watch {
        fn new(pid: u32) -> Watch {
            use std::os::fd::FromRawFd;
            // SAFETY: a pidfd of the program, readable once it ended.
            let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) } as libc::c_int;
            assert!(pidfd >= 0, "the program runs");
            // SAFETY: the new pidfd, owned from here on.
            Watch(unsafe { std::os::fd::OwnedFd::from_raw_fd(pidfd) })
        }

        fn ended_within(&self, timeout: Duration) -> bool {
            use std::os::fd::AsRawFd;
            let mut ended = libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one pollfd of the pidfd above.
            unsafe { libc::poll(&mut ended, 1, timeout.as_millis() as libc::c_int) == 1 }
        }
    }

    /// The program `pid`, watched to tell when it ended.
    #[cfg(windows)]
    struct Watch(std::os::windows::io::OwnedHandle);

    #[cfg(windows)]
    impl Watch {
        fn new(pid: u32) -> Watch {
            use std::os::windows::io::FromRawHandle;
            use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
            // SAFETY: the program's id, opened to wait for its end.
            let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            assert!(!process.is_null(), "the program runs");
            // SAFETY: a new handle that nothing else owns.
            Watch(unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(process as _) })
        }

        fn ended_within(&self, timeout: Duration) -> bool {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
            use windows_sys::Win32::System::Threading::WaitForSingleObject;
            // SAFETY: the process opened above.
            unsafe { WaitForSingleObject(self.0.as_raw_handle() as _, timeout.as_millis() as u32) == WAIT_OBJECT_0 }
        }
    }

    /// The shell of the tmux test, and what it types there.
    #[cfg(unix)]
    mod typed {
        use std::path::Path;

        use crate::pty::Pty;

        /// The shell's name, as its pane is listed.
        pub const NAME: &str = "sh";

        pub fn shell() -> Pty {
            Pty::spawn_command(std::process::Command::new("/bin/sh"), 80, 24, (8, 16), Path::new("/")).unwrap()
        }

        /// Writes 30 lines.
        pub const LINES: &str = "for i in $(seq 30); do echo line $i of the pane; done";
        /// Writes `size`, then the rows and columns of its terminal.
        pub const SIZE: &str = "echo size $(stty size)";

        /// Writes `word`, then the shell's pid.
        pub fn pid_after(word: &str) -> String {
            format!("echo {word} $$")
        }
    }

    /// The shell of the tmux test, and what it types there.
    #[cfg(windows)]
    mod typed {
        use std::path::Path;

        use crate::pty::Pty;

        /// The shell's name, as its pane is listed.
        pub const NAME: &str = "powershell";

        pub fn shell() -> Pty {
            Pty::spawn_line("powershell.exe -NoLogo -NoProfile", 80, 24, Path::new(r"C:\")).unwrap()
        }

        /// Writes 30 lines.
        pub const LINES: &str = r#"1..30 | % { "line $_ of the pane" }"#;
        /// Writes `size`, then the rows and columns of its console.
        pub const SIZE: &str = r#""size $([Console]::WindowHeight) $([Console]::WindowWidth)""#;

        /// Writes `word`, then the shell's pid.
        pub fn pid_after(word: &str) -> String {
            format!(r#""{word} $PID""#)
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
        // As tapust does, which Windows starts without a console.
        #[cfg(windows)]
        crate::console::attach();
        let pid = std::env::var("TAPUST_TEST_RELAY").expect("the pid to relay").parse().expect("a pid");
        relay_pane(pid).expect("tapust relay");
    }

    /// A pane goes on in a tmux pane with its screen: what is typed there
    /// reaches its program, and so does the pane's new size. Another process
    /// takes it from there; back in tmux, its program ends, and so does
    /// `tapust relay`.
    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs tmux and a shell")]
    fn a_pane_goes_on_in_tmux() {
        let sockets = runtime_sockets("tmux");
        let io = PaneIo::start(typed::shell(), term::Terminal::new(80, 24, 1000), || {}).unwrap();
        let (pid, shared) = (io.pty.pid(), io.shared.clone());
        let holder = OnePane(Arc::new(Mutex::new(Some(io))));
        control::bind(&sockets.join("holder.sock"), holder.clone()).unwrap();
        shared.write(format!("{}\r", typed::LINES).as_bytes());
        wait_for_text(&shared, "line 30 of the pane");

        let tmux = Tmux::relaying(tmux_socket("tmux", "tmux"), &sockets, pid);
        tmux.wait_for("line 30 of the pane");
        wait_until("the holder letting the pane go", || holder.0.lock().is_none());
        tmux.run(&["send-keys", "-t", "t", &typed::pid_after("typed"), "Enter"]);
        tmux.wait_for(&format!("typed {pid}"));
        assert!(tmux.run(&["resize-window", "-t", "t", "-x", "90", "-y", "25"]));
        tmux.run(&["send-keys", "-t", "t", typed::SIZE, "Enter"]);
        tmux.wait_for("size 25 90");
        let relays: Vec<PathBuf> =
            client::sockets_in(&sockets).into_iter().filter(|s| !s.ends_with("holder.sock")).collect();
        let [relay] = relays.as_slice() else { panic!("one relay listens: {relays:?}") };
        let listed: Vec<_> = client::panes(relay).unwrap().into_iter().map(|p| (p.pid, p.cols, p.rows, p.name)).collect();
        assert_eq!(listed, [(pid, 90, 25, typed::NAME.to_owned())]);

        // Another process takes the pane from tmux, and tapust relay ends.
        let (handoff, taking) = client::take(relay, pid).unwrap();
        let pty = Pty::adopt(handoff.master).unwrap();
        assert_eq!(pty.pid(), pid);
        let taken = taking.confirm().unwrap();
        let program = Watch::new(pid);
        assert_eq!((handoff.cols, handoff.rows), (90, 25));
        let mut terminal = term::Terminal::new(handoff.cols, handoff.rows, 1000);
        terminal.feed(&handoff.replay);
        assert!(contains(&terminal.replay(), &format!("typed {pid}")), "the screen in tmux comes along");
        let mut io = PaneIo::start(pty, terminal, || {}).unwrap();
        taken.started();
        io.pty.hold();
        wait_until("tmux ending", || !tmux.run(&["has-session"]));
        assert!(!client::sockets_in(&sockets).contains(relay), "tapust relay closed its socket");
        io.shared.write(&handoff.pending);
        io.shared.write(format!("{}\r", typed::pid_after("back")).as_bytes());
        wait_for_text(&io.shared, &format!("back {pid}"));

        // Back in tmux, its program ends, and so does tapust relay.
        *holder.0.lock() = Some(io);
        let tmux = Tmux::relaying(tmux_socket("tmux", "tmux2"), &sockets, pid);
        tmux.wait_for(&format!("back {pid}"));
        tmux.run(&["send-keys", "-t", "t", "exit", "Enter"]);
        assert!(program.ended_within(Duration::from_secs(10)), "the program ended");
        wait_until("tmux ending", || !tmux.run(&["has-session"]));
    }
}
