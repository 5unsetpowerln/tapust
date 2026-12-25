//! The Unix PTY: openpty, a session with the PTY as its controlling
//! terminal, and an I/O thread that polls the master, an eventfd that wakes
//! it and a pidfd that reports the child's exit.
//!
//! A PTY can be handed over to another holder, in this process or another
//! one, that got a copy of its master: the process on it goes on, as its
//! session hangs up only when the last copy of the master closes.

use std::borrow::Borrow;
use std::collections::VecDeque;
use std::ffi::{CStr, OsStr};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use parking_lot::{Mutex, MutexGuard};

use super::{ChildExit, Feed, OTHER_TERMINALS, PaneIo, Program, READ_BUFFER, Shared, parse_window_name};
use crate::shell;

fn cvt(ret: libc::c_int) -> io::Result<libc::c_int> {
    if ret == -1 { Err(io::Error::last_os_error()) } else { Ok(ret) }
}

fn winsize(cols: u16, rows: u16, cell: (u32, u32)) -> libc::winsize {
    libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: (cols as u32 * cell.0).min(u16::MAX as u32) as u16,
        ws_ypixel: (rows as u32 * cell.1).min(u16::MAX as u32) as u16,
    }
}

/// The user's login shell from the password database.
fn login_shell() -> io::Result<PathBuf> {
    let pw = unsafe { libc::getpwuid(libc::getuid()) };
    if pw.is_null() || unsafe { (*pw).pw_shell }.is_null() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no password entry for the current user"));
    }
    let shell = unsafe { CStr::from_ptr((*pw).pw_shell) };
    Ok(PathBuf::from(OsStr::from_bytes(shell.to_bytes())))
}

/// The controlling side of a PTY with a process on the other side.
pub struct Pty {
    master: OwnedFd,
    process: Process,
    started: Instant,
    /// Whether letting the PTY go hangs up its process: not once another
    /// holder has the master.
    hang_up: bool,
}

/// The process on a PTY's other side: the session leader of its slave side.
enum Process {
    /// Started by this Pty: tapust's child, whose exit status it waits for.
    Child(Child),
    /// Handed over with the PTY: its parent reaps it, so its exit shows on
    /// `pidfd` but its status is not known.
    Adopted { pid: libc::pid_t, pidfd: OwnedFd },
}

impl Pty {
    /// Starts `program` with tapust's shell integration, whose prompt
    /// cursor blinks with `cursor_blink`.
    pub fn spawn(
        program: Program,
        cursor_blink: bool,
        cols: u16,
        rows: u16,
        cell: (u32, u32),
        cwd: &Path,
    ) -> io::Result<Pty> {
        let mut env: shell::Env = std::env::vars_os().collect();
        let login = program == Program::LoginShell;
        let argv = match program {
            Program::LoginShell => shell::prepare(vec![login_shell()?.into_os_string()], true, cursor_blink, &mut env),
            Program::Argv(argv) => shell::prepare(argv, false, cursor_blink, &mut env),
            Program::ShellCommand(line) => shell::prepare_command(&line, cursor_blink, &mut env),
        };
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]).env_clear().envs(&env);
        if login {
            let name = Path::new(&argv[0]).file_name().map(|n| n.as_bytes()).unwrap_or(b"sh");
            command.arg0(OsStr::from_bytes(&[b"-", name].concat()));
        }
        Self::spawn_command(command, cols, rows, cell, cwd)
    }

    /// Runs `command` on a new PTY of `cols x rows` cells in `cwd`.
    pub fn spawn_command(mut command: Command, cols: u16, rows: u16, cell: (u32, u32), cwd: &Path) -> io::Result<Pty> {
        let (mut master, mut slave): (RawFd, RawFd) = (-1, -1);
        let size = winsize(cols, rows, cell);
        cvt(unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), &size) })?;
        let master = unsafe { OwnedFd::from_raw_fd(master) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave) };
        // Before any child exists: a child holding the master would keep the
        // PTY open after tapust dies, so its programs would never hang up.
        for fd in [&master, &slave] {
            cvt(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) })?;
        }
        let mut tio: libc::termios = unsafe { std::mem::zeroed() };
        cvt(unsafe { libc::tcgetattr(slave.as_raw_fd(), &mut tio) })?;
        tio.c_iflag |= libc::IUTF8;
        cvt(unsafe { libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &tio) })?;

        command
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave))
            .current_dir(cwd)
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .env("TERM_PROGRAM", "tapust")
            .env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"))
            .env("PWD", cwd);
        // Programs must not mistake tapust for the terminal tapust was started from.
        for var in OTHER_TERMINALS {
            command.env_remove(var);
        }
        // `tapust --save-layout` in the pane asks this tapust, not the one
        // tapust may have been started from.
        match crate::control::path() {
            Some(socket) => command.env(crate::control::ENV, socket),
            None => command.env_remove(crate::control::ENV),
        };
        unsafe {
            command.pre_exec(|| {
                // A new session with the PTY as its controlling terminal.
                if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                for signal in [libc::SIGCHLD, libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGALRM] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        let started = Instant::now();
        let fd = master.as_raw_fd();
        let flags = cvt(unsafe { libc::fcntl(fd, libc::F_GETFL) })?;
        cvt(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) })?;
        Ok(Pty { master, process: Process::Child(child), started, hang_up: true })
    }

    pub fn resize(&self, cols: u16, rows: u16, cell: (u32, u32)) -> io::Result<()> {
        let size = winsize(cols, rows, cell);
        cvt(unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &size) })?;
        Ok(())
    }

    /// A pidfd of the process, which becomes readable when it exits.
    fn pidfd(&self) -> io::Result<OwnedFd> {
        match &self.process {
            Process::Child(child) => pidfd_open(child.id() as libc::pid_t),
            Process::Adopted { pidfd, .. } => pidfd.try_clone(),
        }
    }

    /// Working directory of the foreground process (tmux 3.6 `osdep_get_cwd`).
    pub fn foreground_cwd(&self) -> Option<PathBuf> {
        let fd = self.master.as_raw_fd();
        let pgrp = unsafe { libc::tcgetpgrp(fd) };
        if pgrp == -1 {
            return None;
        }
        std::fs::read_link(format!("/proc/{pgrp}/cwd")).ok().or_else(|| {
            let mut sid: libc::pid_t = 0;
            (unsafe { libc::ioctl(fd, libc::TIOCGSID, &mut sid) } != -1)
                .then(|| std::fs::read_link(format!("/proc/{sid}/cwd")).ok())
                .flatten()
        })
    }

    /// Foreground process name for automatic window names (tmux 3.6
    /// `osdep_get_name` followed by `parse_window_name`).
    pub fn foreground_name(&self) -> Option<String> {
        let pgrp = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        if pgrp == -1 {
            return None;
        }
        let cmdline = std::fs::read(format!("/proc/{pgrp}/cmdline")).ok()?;
        let argv0 = cmdline.split(|b| *b == 0).next()?;
        Some(parse_window_name(&String::from_utf8_lossy(argv0)))
    }
}

/// Handing the PTY over to another holder.
impl Pty {
    /// Goes on with a PTY whose master another holder handed over, and with
    /// the process on it, the session leader of its slave side. Dropped, it
    /// leaves the process be until `hold`, so that a handoff that fails
    /// leaves the process to the holder.
    pub fn adopt(master: OwnedFd) -> io::Result<Pty> {
        let fd = master.as_raw_fd();
        cvt(unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) })?;
        let flags = cvt(unsafe { libc::fcntl(fd, libc::F_GETFL) })?;
        cvt(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) })?;
        let mut pid: libc::pid_t = 0;
        cvt(unsafe { libc::ioctl(fd, libc::TIOCGSID, &mut pid) })?;
        let pidfd = pidfd_open(pid)?;
        Ok(Pty { master, process: Process::Adopted { pid, pidfd }, started: Instant::now(), hang_up: false })
    }

    /// Hangs the process up when dropped, as a PTY tapust started does: a
    /// PTY taken over does once the handoff is done.
    pub fn hold(&mut self) {
        self.hang_up = true;
    }

    /// The process on the other side, the same whichever holder has the PTY.
    pub fn pid(&self) -> u32 {
        match &self.process {
            Process::Child(child) => child.id(),
            Process::Adopted { pid, .. } => *pid as u32,
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        match &mut self.process {
            Process::Child(child) => {
                // Closing the master hangs up the session; SIGHUP covers shells that ignore EOF.
                let pid = child.id() as libc::pid_t;
                if self.hang_up {
                    unsafe { libc::kill(pid, libc::SIGHUP) };
                }
                // A child that has not exited yet is reaped when it does, so it never
                // stays a zombie for the rest of tapust's life, whoever holds its PTY.
                if let Ok(None) = child.try_wait() {
                    let reaper = std::thread::Builder::new().name("pane-reaper".into());
                    let _ = reaper.spawn(move || unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) });
                }
            }
            // Its parent reaps it. The pidfd cannot reach a process that took the pid after it.
            Process::Adopted { pidfd, .. } if self.hang_up => unsafe {
                let info = std::ptr::null::<libc::siginfo_t>();
                libc::syscall(libc::SYS_pidfd_send_signal, pidfd.as_raw_fd(), libc::SIGHUP, info, 0);
            },
            Process::Adopted { .. } => {}
        }
    }
}

fn pidfd_open(pid: libc::pid_t) -> io::Result<OwnedFd> {
    let fd = cvt(unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as libc::c_int)?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The PTY's master as writers and the I/O thread use it, and the eventfd
/// that wakes the I/O thread.
pub(super) struct Port {
    master: RawFd,
    wake: OwnedFd,
}

impl Port {
    /// Writes what the PTY takes without blocking.
    pub(super) fn try_write(&self, bytes: &[u8]) -> usize {
        let n = unsafe { libc::write(self.master, bytes.as_ptr().cast(), bytes.len()) };
        if n > 0 { n as usize } else { 0 }
    }

    pub(super) fn wake(&self) {
        let one: u64 = 1;
        unsafe { libc::write(self.wake.as_raw_fd(), (&one as *const u64).cast(), 8) };
    }

    /// ghostty's password input heuristic: the line discipline is canonical
    /// but does not echo.
    pub(super) fn password_input(&self) -> bool {
        let mut tio: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(self.master, &mut tio) } == -1 {
            return false;
        }
        tio.c_lflag & libc::ICANON != 0 && tio.c_lflag & libc::ECHO == 0
    }
}

impl<T: Feed> PaneIo<T> {
    /// Starts the I/O thread. `notify` runs on the I/O thread when the
    /// terminal becomes dirty or the process exits.
    pub fn start(pty: Pty, term: T, notify: impl Fn() + Send + 'static) -> io::Result<PaneIo<T>> {
        let wake = cvt(unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) })?;
        let shared = Arc::new(Shared {
            term: Mutex::new(term),
            dirty: AtomicBool::new(false),
            news: AtomicBool::new(false),
            want_lock: AtomicBool::new(false),
            exited: OnceLock::new(),
            pending: Mutex::new(VecDeque::new()),
            port: Port { master: pty.master.as_raw_fd(), wake: unsafe { OwnedFd::from_raw_fd(wake) } },
        });
        let mut io = PaneIo { pty, shared, thread: None, stop: Arc::new(AtomicBool::new(false)) };
        io.resume(notify)?;
        Ok(io)
    }

    /// Starts the I/O thread again after `pause`.
    pub fn resume(&mut self, notify: impl Fn() + Send + 'static) -> io::Result<()> {
        if self.thread.is_some() {
            return Ok(());
        }
        let child = matches!(self.pty.process, Process::Child(_));
        let watch = ExitWatch { pidfd: self.pty.pidfd()?, started: self.pty.started, child };
        self.stop.store(false, Ordering::Release);
        let (shared, stop) = (self.shared.clone(), self.stop.clone());
        let thread = std::thread::Builder::new().name("pane-io".into());
        self.thread = Some(thread.spawn(move || io_loop(&shared, &stop, watch, notify))?);
        Ok(())
    }
}

/// Handing the PTY over to another holder.
impl<T: Feed> PaneIo<T> {
    /// Stops the I/O thread once the output it read is in the terminal: the
    /// PTY keeps the rest for whoever reads it next.
    pub fn pause(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.shared.port.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }

    /// Lets the PTY go without hanging up its process, once another holder
    /// has a copy of the master. tapust's own child is still reaped when it
    /// exits.
    pub fn release(mut self) {
        self.pause();
        self.pty.hang_up = false;
    }
}

/// What the next holder of a pane needs to go on with it.
/// What a pane is handed over with: a copy of its PTY's master.
pub type Master = OwnedFd;

/// A pane to hand over to another process.
pub struct Handoff {
    /// A copy of the PTY's master.
    pub master: OwnedFd,
    /// The size of the terminal, which its state is for.
    pub cols: u16,
    pub rows: u16,
    /// The input not written to the PTY yet.
    pub pending: Vec<u8>,
    /// The terminal's state, as `Terminal::replay` writes it.
    pub replay: Vec<u8>,
}

impl<T: Feed + Borrow<term::Terminal>> PaneIo<T> {
    /// Stops the I/O for another holder, with what that needs to go on:
    /// `release` lets the pane go once it took them, `resume` goes on.
    pub fn hand_over(&mut self) -> io::Result<Handoff> {
        let master = self.pty.master.try_clone()?;
        self.pause();
        let guard = self.shared.term.lock();
        let term: &term::Terminal = (*guard).borrow();
        let (cols, rows, replay) = (term.cols(), term.rows(), term.replay());
        drop(guard);
        Ok(Handoff { master, cols, rows, pending: self.shared.pending_input(), replay })
    }
}

impl<T> Shared<T> {
    /// The input not written to the PTY yet, for the next holder to write.
    pub fn pending_input(&self) -> Vec<u8> {
        self.pending.lock().iter().copied().collect()
    }
}

fn io_loop<T: Feed>(shared: &Shared<T>, stop: &AtomicBool, watch: ExitWatch, notify: impl Fn()) {
    let mut buf = vec![0u8; READ_BUFFER].into_boxed_slice();
    let mut filled = 0;
    let mut scratch: Vec<u8> = Vec::new();
    let master = shared.port.master;
    let wake = shared.port.wake.as_raw_fd();
    // Every process closed the slave side.
    let mut eof = false;
    // The child exited, not yet reported.
    let mut exit = None;

    while !stop.load(Ordering::Acquire) {
        let has_pending = !shared.pending.lock().is_empty();
        let watching = exit.is_none() && shared.exited.get().is_none();
        let mut fds = [
            libc::pollfd {
                fd: if eof { -1 } else { master },
                events: libc::POLLIN | if has_pending { libc::POLLOUT } else { 0 },
                revents: 0,
            },
            libc::pollfd { fd: wake, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: if watching { watch.pidfd.as_raw_fd() } else { -1 }, events: libc::POLLIN, revents: 0 },
        ];
        // While output waits behind a busy lock, wake up soon to retry it.
        let timeout = if filled > 0 { 1 } else { -1 };
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) } < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if fds[1].revents & libc::POLLIN != 0 {
            let mut counter = 0u64;
            unsafe { libc::read(wake, (&mut counter as *mut u64).cast(), 8) };
        }
        if fds[0].revents & libc::POLLOUT != 0 {
            let mut pending = shared.pending.lock();
            scratch.clear();
            scratch.extend(pending.iter());
            let n = unsafe { libc::write(master, scratch.as_ptr().cast(), scratch.len()) };
            if n > 0 {
                pending.drain(..n as usize);
            }
        }

        if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 || filled > 0 {
            loop {
                let mut got_data = false;
                while filled < buf.len() {
                    let n = unsafe { libc::read(master, buf[filled..].as_mut_ptr().cast(), buf.len() - filled) };
                    if n > 0 {
                        filled += n as usize;
                        got_data = true;
                    } else {
                        // EIO: every process closed the slave side.
                        eof = n == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EIO);
                        break;
                    }
                }
                if filled == 0 {
                    break;
                }
                let term = match shared.term.try_lock() {
                    Some(term) => term,
                    // The renderer holds the lock: keep reading until the buffer is full.
                    None if filled < buf.len() && !eof => break,
                    None => shared.term.lock(),
                };
                parse(shared, term, &buf[..filled], &notify);
                filled = 0;
                if eof || !got_data || shared.want_lock.load(Ordering::Acquire) {
                    break;
                }
            }
        }
        // The child wrote its last output before it exited, so the read
        // above got it when both were ready.
        if fds[2].revents & libc::POLLIN != 0 {
            match watch.status() {
                Ok(e) => exit = Some(e),
                Err(err) => {
                    eprintln!("tapust: cannot wait for the child process: {err}");
                    break;
                }
            }
        }
        if filled == 0
            && let Some(exit) = exit.take()
        {
            let _ = shared.exited.set(exit);
            notify();
        }
        if eof && filled == 0 && shared.exited.get().is_some() {
            break;
        }
    }
    // What was read goes into the terminal before the thread ends, so that
    // a PTY handed over goes on from where the terminal stopped.
    if filled > 0 {
        parse(shared, shared.term.lock(), &buf[..filled], &notify);
    }
    if let Some(exit) = exit {
        let _ = shared.exited.set(exit);
        notify();
    }
}

/// Parses `bytes` into `term`, writes its replies and tells the application.
fn parse<T: Feed>(shared: &Shared<T>, mut term: MutexGuard<'_, T>, bytes: &[u8], notify: &impl Fn()) {
    term.feed(bytes);
    let replies = term.take_replies();
    let news = term.take_news();
    drop(term);
    if let Some(replies) = replies {
        shared.write(&replies);
    }
    // Output the renderer has not drawn yet already woke the
    // application, but news after that waking needs another.
    let news = news && !shared.news.swap(true, Ordering::AcqRel);
    if !shared.dirty.swap(true, Ordering::AcqRel) || news {
        notify();
    }
}

/// What tells the I/O thread how the process exited.
struct ExitWatch {
    /// Readable once the process exited.
    pidfd: OwnedFd,
    started: Instant,
    /// The process is tapust's child, whose exit status it can wait for.
    child: bool,
}

impl ExitWatch {
    /// How the process exited, as libxev's process watcher reports it (the
    /// siginfo status). WNOWAIT leaves the child for Pty's drop to reap. A
    /// process that is not tapust's child reports 0: its status goes to its
    /// parent.
    fn status(&self) -> io::Result<ChildExit> {
        let runtime = self.started.elapsed();
        if !self.child {
            return Ok(ChildExit { code: 0, runtime });
        }
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let options = libc::WEXITED | libc::WNOWAIT;
        while unsafe { libc::waitid(libc::P_PIDFD, self.pidfd.as_raw_fd() as libc::id_t, &mut info, options) } == -1 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
        Ok(ChildExit { code: unsafe { info.si_status() } as u32, runtime })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::sync::mpsc;
    use std::time::Duration;

    #[derive(Default)]
    struct Recorder(Vec<u8>);

    impl Feed for Recorder {
        fn feed(&mut self, bytes: &[u8]) {
            self.0.extend_from_slice(bytes);
        }

        fn take_replies(&mut self) -> Option<Vec<u8>> {
            None
        }

        fn take_news(&mut self) -> bool {
            false
        }
    }

    fn start(script: &str) -> (PaneIo<Recorder>, mpsc::Receiver<()>) {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(script);
        record(Pty::spawn_command(command, 80, 24, (8, 16), Path::new("/")).unwrap())
    }

    /// Reads `pty` into a recorder.
    fn record(pty: Pty) -> (PaneIo<Recorder>, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let io = PaneIo::start(pty, Recorder::default(), move || {
            let _ = tx.send(());
        })
        .unwrap();
        (io, rx)
    }

    fn wait_for(io: &PaneIo<Recorder>, rx: &mpsc::Receiver<()>, done: impl Fn(&[u8], bool) -> bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            {
                let term = io.shared.term.lock();
                if done(&term.0, io.shared.exited.get().is_some()) {
                    return String::from_utf8_lossy(&term.0).into_owned();
                }
            }
            io.shared.dirty.store(false, Ordering::Release);
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out: {:?}", String::from_utf8_lossy(&io.shared.term.lock().0));
            let _ = rx.recv_timeout(left.min(Duration::from_millis(100)));
        }
    }

    /// The pane stops while output it read waits for the lock the renderer
    /// holds, and lets its PTY go. The next holder goes on with the same
    /// process, and between them the two read all its output once, in order.
    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs /bin/sh")]
    fn a_released_pty_goes_on_with_the_next_holder() {
        let (mut io, rx) = start("seq 1 3000; read x; seq 3001 6000; read x");
        wait_for(&io, &rx, |out, _| out.ends_with(b"3000\r\n"));
        let term = io.shared.term.lock();
        io.shared.write(b"go\r");
        std::thread::sleep(Duration::from_millis(100));
        io.stop.store(true, Ordering::Release);
        io.shared.port.wake();
        std::thread::sleep(Duration::from_millis(50));
        drop(term);
        io.pause();
        let pid = io.pty.pid();
        let master = io.pty.master.try_clone().unwrap();
        let pending = io.shared.pending_input();
        let first = String::from_utf8(std::mem::take(&mut io.shared.term.lock().0)).unwrap();
        let pidfd = io.pty.pidfd().unwrap();
        io.release();
        std::thread::sleep(Duration::from_millis(100));
        let mut exited = libc::pollfd { fd: pidfd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        assert_eq!(unsafe { libc::poll(&mut exited, 1, 0) }, 0, "the process hung up");

        let pty = Pty::adopt(master).unwrap();
        assert_eq!(pty.pid(), pid);
        let (io, rx) = record(pty);
        io.shared.write(&pending);
        io.shared.write(b"\r");
        let rest = wait_for(&io, &rx, |_, exited| exited);
        let lines = |from: u32, to: u32| (from..=to).map(|n| format!("{n}\r\n")).collect::<String>();
        assert_eq!(first + &rest, lines(1, 3000) + "go\r\n" + &lines(3001, 6000) + "\r\n");
    }

    /// The next holder hangs up the process when it lets the PTY go, even
    /// while another copy of the master keeps the PTY open.
    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs /bin/sh")]
    fn an_adopted_pty_hangs_up_its_process_once_held() {
        let (mut io, rx) = start("echo ready; read x");
        wait_for(&io, &rx, |out, _| out.ends_with(b"ready\r\n"));
        io.pause();
        let master = io.pty.master.try_clone().unwrap();
        let spare = master.try_clone().unwrap();
        let pidfd = io.pty.pidfd().unwrap();
        io.release();
        let mut exited = libc::pollfd { fd: pidfd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // Before it is held, as while a handoff can still fail, it leaves the process be.
        let (io, _rx) = record(Pty::adopt(master.try_clone().unwrap()).unwrap());
        drop(io);
        assert_eq!(unsafe { libc::poll(&mut exited, 1, 100) }, 0, "the process hung up before it was held");
        let mut pty = Pty::adopt(master).unwrap();
        pty.hold();
        let (io, _rx) = record(pty);
        drop(io);
        assert_eq!(unsafe { libc::poll(&mut exited, 1, 10_000) }, 1, "the process did not end");
        drop(spare);
    }

    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs /bin/sh")]
    fn reads_output_and_detects_exit() {
        let (io, rx) = start("printf 'hello from pty'");
        let out = wait_for(&io, &rx, |_, exited| exited);
        assert!(out.contains("hello from pty"), "{out:?}");
    }

    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs /bin/sh")]
    fn exit_reports_the_status_and_runtime() {
        let (io, rx) = start("exit 3");
        wait_for(&io, &rx, |_, exited| exited);
        let exit = *io.shared.exited.get().unwrap();
        assert_eq!(exit.code, 3);
        assert!(exit.runtime < Duration::from_secs(5), "{exit:?}");
        let (io, rx) = start("kill -9 $$");
        wait_for(&io, &rx, |_, exited| exited);
        assert_eq!(io.shared.exited.get().unwrap().code, 9);
    }

    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs /bin/sh")]
    fn exit_does_not_wait_for_the_pty_to_close() {
        // The background sleep keeps the slave side open.
        let started = Instant::now();
        let (io, rx) = start("trap '' HUP; sleep 3 & printf done");
        let out = wait_for(&io, &rx, |_, exited| exited);
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        assert_eq!(out, "done");
        assert_eq!(io.shared.exited.get().unwrap().code, 0);
    }

    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs /bin/sh")]
    fn window_size_reaches_the_child() {
        let (io, rx) = start("read _; stty size");
        io.pty.resize(100, 37, (8, 16)).unwrap();
        io.shared.write(b"\n");
        let out = wait_for(&io, &rx, |_, exited| exited);
        assert!(out.contains("37 100"), "{out:?}");
    }

    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs /bin/sh")]
    fn foreground_cwd_and_name_follow_the_process() {
        let (io, rx) = start("cd /usr/share && printf ready; exec sleep 5");
        wait_for(&io, &rx, |out, _| out.ends_with(b"ready"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while io.pty.foreground_name().as_deref() != Some("sleep") {
            assert!(Instant::now() < deadline, "name: {:?}", io.pty.foreground_name());
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(io.pty.foreground_cwd(), Some(PathBuf::from("/usr/share")));
    }

    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs /bin/sh")]
    fn large_input_does_not_block_the_writer() {
        let (io, rx) = start("stty -echo -icanon; printf ready; head -c 1048576 > /dev/null; printf done");
        wait_for(&io, &rx, |out, _| out.ends_with(b"ready"));
        let chunk = vec![b'x'; 64 * 1024];
        let started = Instant::now();
        for _ in 0..16 {
            io.shared.write(&chunk);
        }
        assert!(started.elapsed() < Duration::from_secs(1), "the write blocked the caller");
        let out = wait_for(&io, &rx, |_, exited| exited);
        assert!(out.ends_with("done"), "{out:?}");
    }

    /// A directory under the test binary's target directory, for a shell's
    /// home and XDG directories.
    fn scratch(name: &str) -> PathBuf {
        let exe = std::env::current_exe().unwrap();
        let target = exe.parent().and_then(Path::parent).unwrap();
        let dir = target.join("test-scratch").join(format!("{name}-{}", std::process::id()));
        for sub in ["config", "data", "run"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        dir
    }

    /// `shell` with tapust's shell integration, on a terminal, with its home
    /// and XDG directories in a scratch directory.
    fn start_shell(shell: &str) -> PaneIo<term::Terminal> {
        let home = scratch(shell);
        let mut env: shell::Env = [
            ("PATH", std::env::var_os("PATH").unwrap_or_default()),
            ("HOME", home.clone().into_os_string()),
            ("XDG_CONFIG_HOME", home.join("config").into_os_string()),
            ("XDG_DATA_HOME", home.join("data").into_os_string()),
            ("XDG_RUNTIME_DIR", home.join("run").into_os_string()),
        ]
        .into_iter()
        .map(|(k, v)| (OsString::from(k), v))
        .collect();
        let argv = shell::prepare(vec![shell.into()], false, true, &mut env);
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]).env_clear().envs(&env);
        let pty = Pty::spawn_command(command, 80, 24, (8, 16), Path::new("/")).unwrap();
        PaneIo::start(pty, term::Terminal::new(80, 24, 100), || {}).unwrap()
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// After `cd`, while the shell runs a program that is elsewhere, a split
    /// pane starts where the shell is, not where the program is.
    fn split_pane_starts_where_the_shell_is(shell: &str) {
        let io = start_shell(shell);
        io.shared.write(b"cd /usr/share\r");
        io.shared.write(b"sh -c 'cd / && exec sleep 5'\r");
        wait_until("sleep in the foreground", || io.pty.foreground_name().as_deref() == Some("sleep"));
        assert_eq!(io.pty.foreground_cwd(), Some(PathBuf::from("/")));
        assert_eq!(io.cwd(), Some(PathBuf::from("/usr/share")));
    }

    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs fish")]
    fn split_pane_starts_where_fish_is() {
        split_pane_starts_where_the_shell_is("fish");
    }

    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs bash")]
    fn split_pane_starts_where_bash_is() {
        split_pane_starts_where_the_shell_is("bash");
    }
}
