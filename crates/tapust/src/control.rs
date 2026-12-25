//! Requests to the tapust running the panes, over a Unix socket (on
//! Windows, a named pipe) whose path the panes get in TAPUST_SOCKET:
//! `tapust --save-layout FILE` asks it to write its layout there. On Unix
//! the socket is $XDG_RUNTIME_DIR/tapust/PID.sock, where the user's other
//! processes find it too: it lists tapust's panes and hands one over to
//! another process, which goes on with its program.
//!
//! A request is one line:
//!
//! - `save-layout PATH`, with an absolute path escaped as in the layout
//!   file, is answered `ok` or `error REASON`.
//! - `list` is answered `ok`, then a line `PID COLS ROWS NAME TITLE` for
//!   each pane, the name and title escaped as the path is and the name's
//!   spaces as `%20`.
//! - `give PID` is answered `ok COLS ROWS PENDING REPLAY`, sent with a copy
//!   of the PTY master of the pane running PID, then the PENDING bytes of
//!   input not written to the PTY yet and the REPLAY bytes of the
//!   terminal's state. The pane stops until the client sends `taken`, and
//!   `ok` is the answer. The holder keeps its copy of the PTY until the
//!   client sends `started` once the pane runs there: then the pane goes
//!   without hanging up its program. Without `taken` or `started`, the pane
//!   goes on, so that a client that fails on the way leaves it running.
//! - `tmux PID` has tmux run in the pane running PID, as if it had been
//!   started there, which moves the pane's program into the session it
//!   makes. It is answered `ok` once the program moved, or `error REASON`.
//! - `back PID` takes the program PID back from tmux, into the pane it
//!   came from if that still shows tmux, or else into a new tab. It is
//!   answered `ok` once the program runs there, or `error REASON`.
//! - `origin PID` asks the relay that holds PID in tmux for the socket of
//!   the process it took the program from. It is answered `ok PATH`, the
//!   path escaped as in the layout file, or `error REASON`.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

#[cfg(unix)]
use crate::pty::Handoff;
use crate::{layout, mainloop};

pub use sys::remove;

/// The variable that gives the panes the socket.
pub const ENV: &str = "TAPUST_SOCKET";

static PATH: OnceLock<PathBuf> = OnceLock::new();

/// The socket's path once tapust listens, for the panes' environment.
pub fn path() -> Option<&'static Path> {
    PATH.get().map(PathBuf::as_path)
}

/// What the requests ask of the process that listens.
pub trait Host {
    /// Writes the layout to `path`.
    fn save_layout(&self, path: &Path) -> Result<(), String>;
    /// The panes whose programs run.
    #[cfg(unix)]
    fn panes(&self) -> Vec<PaneInfo>;
    /// Stops the pane running `pid` for another process.
    #[cfg(unix)]
    fn give(&self, pid: u32) -> Result<Handoff, String>;
    /// Ends the handoff of the pane running `pid`: taken, the pane goes
    /// without hanging up its program; else it goes on. It is taken once
    /// the client was answered and runs the pane, so a process may end once
    /// it let go.
    #[cfg(unix)]
    fn settle(&self, pid: u32, taken: bool);
    /// Runs tmux in the pane running `pid`, as if it had been started
    /// there, which moves the pane's program into the session it makes.
    #[cfg(unix)]
    fn tmux(&self, pid: u32) -> Result<Moving, String> {
        Err(format!("this process cannot run tmux in the pane of {pid}"))
    }
    /// Takes the program `pid` back from tmux, into the pane it came from
    /// if that still shows tmux, or else into a new tab.
    #[cfg(unix)]
    fn back(&self, pid: u32) -> Result<Moving, String> {
        Err(format!("this process cannot take {pid} back"))
    }
    /// The socket of the process that the relay holding the program `pid`
    /// took it from.
    #[cfg(unix)]
    fn origin(&self, pid: u32) -> Result<PathBuf, String> {
        Err(format!("{pid} is not in tmux"))
    }
}

/// Tells once whether a program moved, into tmux or back, or why not.
#[cfg(unix)]
pub type Moving = std::sync::mpsc::Receiver<Result<(), String>>;

/// A pane as `list` gives it.
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneInfo {
    /// Its program's process, which names the pane wherever it goes.
    pub pid: u32,
    pub cols: u16,
    pub rows: u16,
    /// The name of the program in the foreground.
    pub name: String,
    pub title: String,
}

#[cfg(unix)]
impl PaneInfo {
    /// The pane's line in the answer to `list`.
    fn line(&self) -> Vec<u8> {
        let mut line = format!("{} {} {} ", self.pid, self.cols, self.rows).into_bytes();
        let mut name = Vec::new();
        layout::encode(self.name.as_bytes(), &mut name);
        for b in name {
            match b {
                b' ' => line.extend_from_slice(b"%20"),
                b => line.push(b),
            }
        }
        line.push(b' ');
        layout::encode(self.title.as_bytes(), &mut line);
        line.push(b'\n');
        line
    }
}

thread_local! {
    /// What answers the requests on the main thread.
    static MAIN: RefCell<Option<Box<dyn Host>>> = const { RefCell::new(None) };
}

/// Listens for requests on a thread of its own, which has `host` answer
/// them on the main thread, where the windows are.
pub fn listen(host: impl Host + 'static) -> Result<(), String> {
    MAIN.with_borrow_mut(|main| *main = Some(Box::new(host)));
    sys::listen(MainThread)
}

/// Listens for requests on a thread of its own, which has `host` answer
/// them on the threads of the clients: for a process with no windows,
/// whose host keeps what it holds behind locks of its own.
#[cfg(unix)]
pub fn listen_threaded(host: impl Host + Send + Sync + 'static) -> Result<(), String> {
    sys::listen(host)
}

/// Answers the clients of a socket at `path` with `host`, as `listen` does.
#[cfg(all(test, unix))]
pub(crate) fn bind(path: &Path, host: impl Host + Send + Sync + 'static) -> std::io::Result<()> {
    sys::bind(path, host)
}

/// Has the main thread's host answer, waiting 10 s for it.
fn on_main_thread<R: Send + 'static>(
    ask: impl FnOnce(&dyn Host) -> Result<R, String> + Send + 'static,
) -> Result<R, String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    mainloop::call(move || {
        let answer = MAIN.with_borrow(|main| match main {
            Some(host) => ask(host.as_ref()),
            None => Err("tapust is ending".to_owned()),
        });
        let _ = sender.send(answer);
    });
    receiver.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| Err("tapust did not answer".to_owned()))
}

/// The main thread's host, asked from the socket's threads.
struct MainThread;

impl Host for MainThread {
    fn save_layout(&self, path: &Path) -> Result<(), String> {
        let path = path.to_owned();
        on_main_thread(move |host| host.save_layout(&path))
    }

    #[cfg(unix)]
    fn panes(&self) -> Vec<PaneInfo> {
        on_main_thread(|host| Ok(host.panes())).unwrap_or_default()
    }

    #[cfg(unix)]
    fn give(&self, pid: u32) -> Result<Handoff, String> {
        let given = on_main_thread(move |host| host.give(pid));
        if given.is_err() {
            // A pane the main thread stopped after the wait goes on.
            self.settle(pid, false);
        }
        given
    }

    #[cfg(unix)]
    fn settle(&self, pid: u32, taken: bool) {
        let _ = on_main_thread(move |host| {
            host.settle(pid, taken);
            Ok(())
        });
    }

    #[cfg(unix)]
    fn tmux(&self, pid: u32) -> Result<Moving, String> {
        on_main_thread(move |host| host.tmux(pid))
    }

    #[cfg(unix)]
    fn back(&self, pid: u32) -> Result<Moving, String> {
        on_main_thread(move |host| host.back(pid))
    }

    #[cfg(unix)]
    fn origin(&self, pid: u32) -> Result<PathBuf, String> {
        on_main_thread(move |host| host.origin(pid))
    }
}

/// What a request asks.
#[derive(Debug, PartialEq, Eq)]
enum Request {
    SaveLayout(PathBuf),
    #[cfg(unix)]
    List,
    #[cfg(unix)]
    Give(u32),
    #[cfg(unix)]
    Tmux(u32),
    #[cfg(unix)]
    Back(u32),
    #[cfg(unix)]
    Origin(u32),
}

fn parse_request(line: &[u8]) -> Option<Request> {
    let line = line.strip_suffix(b"\n")?;
    if let Some(path) = line.strip_prefix(b"save-layout ") {
        let path = layout::path_from_bytes(layout::decode(path)?)?;
        return path.is_absolute().then_some(Request::SaveLayout(path));
    }
    #[cfg(unix)]
    if line == b"list" {
        return Some(Request::List);
    }
    #[cfg(unix)]
    if let Some((word, pid)) = std::str::from_utf8(line).ok().and_then(|line| line.split_once(' ')) {
        let pid = pid.parse().ok()?;
        return match word {
            "give" => Some(Request::Give(pid)),
            "tmux" => Some(Request::Tmux(pid)),
            "back" => Some(Request::Back(pid)),
            "origin" => Some(Request::Origin(pid)),
            _ => None,
        };
    }
    None
}

/// Reads one request from `stream` and answers it with `host`.
fn serve(stream: &sys::Stream, host: &dyn Host) {
    let mut line = Vec::new();
    let request = match BufReader::new(stream).read_until(b'\n', &mut line) {
        Ok(_) => parse_request(&line).ok_or_else(|| "unknown request".to_owned()),
        Err(err) => Err(err.to_string()),
    };
    match request {
        Ok(Request::SaveLayout(path)) => answer(stream, host.save_layout(&path)),
        #[cfg(unix)]
        Ok(Request::List) => sys::list(stream, host),
        #[cfg(unix)]
        Ok(Request::Give(pid)) => sys::give(stream, host, pid),
        // A move takes its time on this thread, not on the host's.
        #[cfg(unix)]
        Ok(Request::Tmux(pid)) => answer(stream, awaited(host.tmux(pid), "the pane went before tmux took it")),
        #[cfg(unix)]
        Ok(Request::Back(pid)) => answer(stream, awaited(host.back(pid), "tapust went before the program came back")),
        #[cfg(unix)]
        Ok(Request::Origin(pid)) => answer_path(stream, host.origin(pid)),
        Err(err) => answer(stream, Err(err)),
    }
}

/// Waits for the end of a move, into tmux or back: `unanswered` if the
/// mover went without telling.
#[cfg(unix)]
fn awaited(moving: Result<Moving, String>, unanswered: &str) -> Result<(), String> {
    moving?.recv().unwrap_or_else(|_| Err(unanswered.to_owned()))
}

/// Writes `ok PATH`, the path escaped as in the layout file, or `error
/// REASON`.
#[cfg(unix)]
fn answer_path(mut stream: &sys::Stream, path: Result<PathBuf, String>) {
    let bytes = path.and_then(|path| {
        layout::path_bytes(&path).map(<[u8]>::to_vec).ok_or_else(|| format!("{} is not Unicode", path.display()))
    });
    match bytes {
        Ok(bytes) => {
            let mut line = b"ok ".to_vec();
            layout::encode(&bytes, &mut line);
            line.push(b'\n');
            let _ = stream.write_all(&line);
        }
        Err(err) => answer(stream, Err(err)),
    }
}

/// Writes `ok` or `error REASON`.
fn answer(mut stream: &sys::Stream, reply: Result<(), String>) {
    let reply = match reply {
        Ok(()) => "ok\n".to_owned(),
        Err(err) => format!("error {}\n", err.replace('\n', " ")),
    };
    let _ = stream.write_all(reply.as_bytes());
}

/// Asks the tapust running this pane to write its layout to `file`.
pub fn save_layout(file: &Path) -> Result<(), String> {
    let socket = std::env::var_os(ENV).ok_or("not in a tapust pane: TAPUST_SOCKET is not set")?;
    let socket = Path::new(&socket);
    let file = std::path::absolute(file).map_err(|err| format!("{}: {err}", file.display()))?;
    let fail = |err: std::io::Error| format!("cannot reach tapust at {}: {err}", socket.display());
    request(sys::connect(socket).map_err(fail)?, &file).map_err(|err| err.unwrap_or_else(fail))
}

/// Sends the request for `file` and reads the reply: the reason tapust gave,
/// or the error of the exchange.
fn request(mut stream: impl Read + Write, file: &Path) -> Result<(), Result<String, std::io::Error>> {
    let mut line = b"save-layout ".to_vec();
    let bytes = layout::path_bytes(file).ok_or_else(|| Ok(format!("{} is not Unicode", file.display())))?;
    layout::encode(bytes, &mut line);
    line.push(b'\n');
    stream.write_all(&line).map_err(Err)?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).map_err(Err)?;
    match reply.trim_end_matches('\n') {
        "ok" => Ok(()),
        reply => Err(Ok(reply.strip_prefix("error ").unwrap_or("tapust did not answer").to_owned())),
    }
}

/// What a process that takes a pane over asks of the pane's holder.
#[cfg(unix)]
pub mod client {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};

    use super::{Handoff, PaneInfo, sys};
    use crate::layout;

    /// $XDG_RUNTIME_DIR/tapust, where each process that holds panes has
    /// its socket.
    pub fn dir() -> Result<PathBuf, String> {
        sys::dir()
    }

    /// The sockets in `dir`.
    pub fn sockets_in(dir: &Path) -> Vec<PathBuf> {
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
        let mut sockets: Vec<PathBuf> =
            entries.map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|ext| ext == "sock")).collect();
        sockets.sort();
        sockets
    }

    /// The panes the process at `socket` holds.
    pub fn panes(socket: &Path) -> Result<Vec<PaneInfo>, String> {
        let fail = |err: std::io::Error| format!("cannot ask {}: {err}", socket.display());
        let mut stream = sys::connect(socket).map_err(fail)?;
        stream.write_all(b"list\n").map_err(fail)?;
        let mut reader = BufReader::new(stream);
        let mut line = Vec::new();
        reader.read_until(b'\n', &mut line).map_err(fail)?;
        if line != b"ok\n" {
            return Err(refusal(&line));
        }
        let mut panes = Vec::new();
        for line in reader.split(b'\n') {
            let line = line.map_err(fail)?;
            let answered = || format!("{} answered {:?}", socket.display(), String::from_utf8_lossy(&line));
            panes.push(parse_pane(&line).ok_or_else(answered)?);
        }
        Ok(panes)
    }

    /// A pane's line in the answer to `list`.
    fn parse_pane(line: &[u8]) -> Option<PaneInfo> {
        fn number<T: std::str::FromStr>(field: Option<&[u8]>) -> Option<T> {
            std::str::from_utf8(field?).ok()?.parse().ok()
        }
        fn text(field: Option<&[u8]>) -> Option<String> {
            String::from_utf8(layout::decode(field?)?).ok()
        }
        let mut fields = line.splitn(5, |&b| b == b' ');
        Some(PaneInfo {
            pid: number(fields.next())?,
            cols: number(fields.next())?,
            rows: number(fields.next())?,
            name: text(fields.next())?,
            title: text(fields.next())?,
        })
    }

    /// Asks the process at `socket` to run tmux in its pane running `pid`,
    /// as if it had been started there: Ok once the pane's program moved
    /// into the session tmux made.
    pub fn tmux(socket: &Path, pid: u32) -> Result<(), String> {
        let fail = |err: std::io::Error| format!("cannot ask {} for tmux: {err}", socket.display());
        let line = ask(socket, &format!("tmux {pid}\n")).map_err(fail)?;
        if line == b"ok\n" { Ok(()) } else { Err(refusal(&line)) }
    }

    /// Asks the process at `socket` to take the program `pid` back from
    /// tmux: Ok once the program runs in a pane there.
    pub fn back(socket: &Path, pid: u32) -> Result<(), String> {
        let fail = |err: std::io::Error| format!("cannot ask {} for {pid}: {err}", socket.display());
        let line = ask(socket, &format!("back {pid}\n")).map_err(fail)?;
        if line == b"ok\n" { Ok(()) } else { Err(refusal(&line)) }
    }

    /// The socket of the process that the relay at `socket` took the
    /// program `pid` from.
    pub fn origin(socket: &Path, pid: u32) -> Result<PathBuf, String> {
        let fail = |err: std::io::Error| format!("cannot ask {} where {pid} came from: {err}", socket.display());
        let line = ask(socket, &format!("origin {pid}\n")).map_err(fail)?;
        let Some(path) = line.strip_prefix(b"ok ").and_then(|path| path.strip_suffix(b"\n")) else {
            return Err(refusal(&line));
        };
        let answered = || format!("{} answered {:?}", socket.display(), String::from_utf8_lossy(&line));
        layout::decode(path).and_then(layout::path_from_bytes).ok_or_else(answered)
    }

    /// Sends the one-line `request` to the process at `socket`, and reads
    /// the line it answers.
    fn ask(socket: &Path, request: &str) -> std::io::Result<Vec<u8>> {
        let mut stream = sys::connect(socket)?;
        stream.write_all(request.as_bytes())?;
        let mut line = Vec::new();
        BufReader::new(stream).read_until(b'\n', &mut line)?;
        Ok(line)
    }

    /// A pane its holder stopped for this process, until `confirm`; dropped,
    /// it goes on with its holder.
    pub struct Taking(UnixStream);

    /// A pane its holder stopped for good, which it goes on with if this is
    /// dropped before `started`.
    pub struct Taken(UnixStream);

    /// Asks the process at `socket` for its pane running `pid`: its PTY and
    /// state, which are the caller's to make ready before `confirm`.
    pub fn take(socket: &Path, pid: u32) -> Result<(Handoff, Taking), String> {
        let fail = |err: std::io::Error| format!("cannot take {pid} from {}: {err}", socket.display());
        let mut stream = sys::connect(socket).map_err(fail)?;
        stream.write_all(format!("give {pid}\n").as_bytes()).map_err(fail)?;
        let (first, master) = recv_with_fd(&stream).map_err(fail)?;
        let mut reader = BufReader::new(std::io::Cursor::new(first).chain(&stream));
        let mut line = Vec::new();
        reader.read_until(b'\n', &mut line).map_err(fail)?;
        let header = std::str::from_utf8(&line).ok().and_then(|l| l.strip_suffix('\n')?.strip_prefix("ok "));
        let Some(header) = header else { return Err(refusal(&line)) };
        let mut fields = header.split(' ').map(str::parse::<usize>);
        let mut next = || fields.next().and_then(Result::ok);
        let (Some(cols), Some(rows), Some(pending), Some(replay)) = (next(), next(), next(), next()) else {
            return Err(format!("{} answered {header:?}", socket.display()));
        };
        let master = master.ok_or_else(|| format!("{} sent no PTY", socket.display()))?;
        let mut bytes = vec![0; pending + replay];
        reader.read_exact(&mut bytes).map_err(fail)?;
        drop(reader);
        let replay = bytes.split_off(pending);
        let size = |n: usize| u16::try_from(n).map_err(|_| format!("{} answered {header:?}", socket.display()));
        let handoff = Handoff { master, cols: size(cols)?, rows: size(rows)?, pending: bytes, replay };
        Ok((handoff, Taking(stream)))
    }

    impl Taking {
        /// Has the holder stop for good. It keeps its copy of the PTY until
        /// `Taken::started`, and goes on with the pane if the caller goes
        /// before that, so what can fail is best made ready before this.
        pub fn confirm(self) -> Result<Taken, String> {
            let Taking(mut stream) = self;
            let fail = |err: std::io::Error| format!("the pane's holder did not let it go: {err}");
            stream.write_all(b"taken\n").map_err(fail)?;
            let mut line = Vec::new();
            BufReader::new(&stream).read_until(b'\n', &mut line).map_err(fail)?;
            match line == b"ok\n" {
                true => Ok(Taken(stream)),
                false => Err("the pane's holder went on with it".to_owned()),
            }
        }
    }

    impl Taken {
        /// Tells the holder that the pane runs here, so that it lets go of
        /// its copy of the PTY.
        pub fn started(mut self) {
            let _ = self.0.write_all(b"started\n");
        }
    }

    /// The reason in an `error REASON` answer.
    fn refusal(line: &[u8]) -> String {
        let line = String::from_utf8_lossy(line);
        line.trim_end_matches('\n').strip_prefix("error ").unwrap_or("no answer").to_owned()
    }

    /// Reads what came first, with the fd sent with it.
    fn recv_with_fd(stream: &UnixStream) -> std::io::Result<(Vec<u8>, Option<OwnedFd>)> {
        let mut buf = vec![0u8; 1 << 16];
        // u64s for the alignment of the control message's header.
        let mut control = [0u64; 4];
        let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
        // SAFETY: a message of zeros is empty; its buffers are set below.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = size_of_val(&control) as _;
        let n = loop {
            // SAFETY: the message points at live buffers of the sizes it gives.
            let n = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
            if n >= 0 {
                break n as usize;
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                return Err(err);
            }
        };
        buf.truncate(n);
        let mut fd = None;
        // SAFETY: the headers the kernel wrote in the control buffer, and
        // the fds they carry, which this process now owns.
        unsafe {
            let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
            while !cmsg.is_null() {
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    let raw = std::ptr::read_unaligned(libc::CMSG_DATA(cmsg).cast::<libc::c_int>());
                    fd = Some(OwnedFd::from_raw_fd(raw));
                }
                cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
            }
        }
        Ok((buf, fd))
    }
}

#[cfg(unix)]
mod sys {
    use std::io::{BufRead, BufReader, Write};
    use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use super::{Handoff, Host, PATH, answer, path, serve};

    pub type Stream = UnixStream;

    /// How long a client may take to send its request.
    const REQUEST: Duration = Duration::from_secs(1);
    /// How long a pane given waits for its taker, and the taker for answers.
    const TAKING: Duration = Duration::from_secs(10);

    /// $XDG_RUNTIME_DIR/tapust, where each process has its socket.
    pub(super) fn dir() -> Result<PathBuf, String> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
        Ok(Path::new(&runtime).join("tapust"))
    }

    /// Listens at $XDG_RUNTIME_DIR/tapust/PID.sock.
    pub fn listen(host: impl Host + Send + Sync + 'static) -> Result<(), String> {
        let dir = dir()?;
        let path = dir.join(format!("{}.sock", std::process::id()));
        let fail = |err: std::io::Error| format!("cannot listen at {}: {err}", path.display());
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(fail)?;
        // One left by an earlier process with this id.
        let _ = std::fs::remove_file(&path);
        bind(&path, host).map_err(fail)?;
        let _ = PATH.set(path);
        Ok(())
    }

    /// Answers the clients of a socket at `path` with `host`, each on a
    /// thread of its own: a pane given waits for its taker without keeping
    /// the others waiting.
    pub(super) fn bind(path: &Path, host: impl Host + Send + Sync + 'static) -> std::io::Result<()> {
        let listener = UnixListener::bind(path)?;
        let host = Arc::new(host);
        let accept = move || {
            for stream in listener.incoming().flatten() {
                // A client that does not send its request within a second is dropped.
                let _ = stream.set_read_timeout(Some(REQUEST));
                let _ = stream.set_write_timeout(Some(TAKING));
                let host = host.clone();
                let client = std::thread::Builder::new().name("control-client".into());
                let _ = client.spawn(move || serve(&stream, &*host));
            }
        };
        std::thread::Builder::new().name("control".into()).spawn(accept)?;
        Ok(())
    }

    /// Removes the socket as tapust ends.
    pub fn remove() {
        if let Some(path) = path() {
            let _ = std::fs::remove_file(path);
        }
    }

    pub(super) fn connect(socket: &Path) -> std::io::Result<UnixStream> {
        let stream = UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(TAKING))?;
        Ok(stream)
    }

    /// Answers `list` with the panes of `host`.
    pub(super) fn list(mut stream: &UnixStream, host: &dyn Host) {
        let mut out = b"ok\n".to_vec();
        for pane in host.panes() {
            out.extend(pane.line());
        }
        let _ = stream.write_all(&out);
    }

    /// Answers `give PID`: the pane's PTY master and state, then `ok` once
    /// the client took them. The pane goes once the client started it.
    pub(super) fn give(stream: &UnixStream, host: &dyn Host, pid: u32) {
        let Handoff { master, cols, rows, pending, replay } = match host.give(pid) {
            Ok(handoff) => handoff,
            Err(err) => return answer(stream, Err(err)),
        };
        let header = format!("ok {cols} {rows} {} {}\n", pending.len(), replay.len());
        let sent = send_with_fd(stream, header.as_bytes(), master.as_fd()).and_then(|()| {
            let mut writer = stream;
            writer.write_all(&pending)?;
            writer.write_all(&replay)
        });
        // The client has a copy of its own.
        drop(master);
        let _ = stream.set_read_timeout(Some(TAKING));
        let heard = |expected: &[u8]| {
            let mut line = Vec::new();
            BufReader::new(stream).read_until(b'\n', &mut line).is_ok() && line == expected
        };
        let taken = sent.is_ok() && heard(b"taken\n");
        // A client that goes before it tells that the pane runs there, as one
        // that failed on the way, leaves it here, where the PTY stayed open.
        let mut writer = stream;
        let started = taken && writer.write_all(b"ok\n").is_ok() && heard(b"started\n");
        host.settle(pid, started);
    }

    /// Sends `bytes` with a copy of `fd`.
    fn send_with_fd(stream: &UnixStream, bytes: &[u8], fd: BorrowedFd<'_>) -> std::io::Result<()> {
        // u64s for the alignment of the control message's header.
        let mut control = [0u64; 4];
        let mut iov = libc::iovec { iov_base: bytes.as_ptr() as *mut libc::c_void, iov_len: bytes.len() };
        // SAFETY: a message of zeros is empty; its buffers are set below.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        // SAFETY: CMSG_SPACE and CMSG_LEN only compute sizes, and the control
        // buffer has room for the header and one fd.
        unsafe {
            msg.msg_controllen = libc::CMSG_SPACE(size_of::<libc::c_int>() as u32) as _;
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(size_of::<libc::c_int>() as u32) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(cmsg).cast::<libc::c_int>(), fd.as_raw_fd());
        }
        let sent = loop {
            // SAFETY: the message points at live buffers of the sizes it gives.
            let sent = unsafe { libc::sendmsg(stream.as_raw_fd(), &msg, libc::MSG_NOSIGNAL) };
            if sent >= 0 {
                break sent as usize;
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                return Err(err);
            }
        };
        // What the socket did not take at once goes as plain bytes.
        let mut writer = stream;
        writer.write_all(&bytes[sent..])
    }
}

#[cfg(windows)]
mod sys {
    use std::fs::File;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{ERROR_PIPE_CONNECTED, GetLastError, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
        PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    use super::{MainThread, PATH, serve};

    pub type Stream = File;

    /// Listens at \\.\pipe\tapust-PID on a thread of its own, which has
    /// each request answered on the main thread.
    pub fn listen(host: MainThread) -> Result<(), String> {
        let name = format!(r"\\.\pipe\tapust-{}", std::process::id());
        let fail = |err: std::io::Error| format!("cannot listen at {name}: {err}");
        let wide: Vec<u16> = std::ffi::OsStr::new(&name).encode_wide().chain([0]).collect();
        let first = instance(&wide).map_err(fail)?;
        let accept = move || {
            let mut next = Some(first);
            // Each client gets an instance of the pipe; the next one is made
            // once it is answered.
            while let Some(pipe) = next.take().or_else(|| instance(&wide).ok()) {
                if connected(&pipe) {
                    serve(&pipe, &host);
                }
            }
        };
        std::thread::Builder::new().name("control".into()).spawn(accept).map_err(fail)?;
        let _ = PATH.set(PathBuf::from(name));
        Ok(())
    }

    /// The pipe goes with the process.
    pub fn remove() {}

    fn instance(name: &[u16]) -> std::io::Result<File> {
        // SAFETY: a NUL-terminated name and no security attributes (the
        // default: only this user and the system can write to the pipe).
        let handle = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                4096,
                4096,
                0,
                std::ptr::null(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: a new handle, which the File owns.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    /// Waits for a client of `pipe`.
    fn connected(pipe: &File) -> bool {
        // SAFETY: the pipe's own handle, waited on without overlapped I/O.
        let ok = unsafe { ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) } != 0;
        // A client that came between the pipe's making and the wait.
        ok || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED
    }

    /// Opens the pipe, which is briefly missing or busy while tapust answers
    /// another client.
    pub(super) fn connect(pipe: &Path) -> std::io::Result<File> {
        const ERROR_FILE_NOT_FOUND: i32 = 2;
        const ERROR_PIPE_BUSY: i32 = 231;
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match std::fs::OpenOptions::new().read(true).write(true).open(pipe) {
                Err(err)
                    if Instant::now() < deadline
                        && matches!(err.raw_os_error(), Some(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY)) =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                opened => return opened,
            }
        }
    }
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use parking_lot::Mutex;

    use super::*;
    use crate::pty::{PaneIo, Pty, Shared};

    /// A directory of its own for each test's socket.
    fn test_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-control").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The layouts asked for, and the results to answer the next ones with.
    #[derive(Default)]
    struct Asked {
        paths: Vec<PathBuf>,
        results: Vec<Result<(), String>>,
    }

    /// Records the layouts asked for, answering each with the next result.
    #[derive(Clone, Default)]
    struct Layouts(Arc<Mutex<Asked>>);

    impl Host for Layouts {
        fn save_layout(&self, path: &Path) -> Result<(), String> {
            let mut layouts = self.0.lock();
            layouts.paths.push(path.to_owned());
            layouts.results.remove(0)
        }

        fn panes(&self) -> Vec<PaneInfo> {
            Vec::new()
        }

        fn give(&self, _: u32) -> Result<Handoff, String> {
            Err("no panes here".to_owned())
        }

        fn settle(&self, _: u32, _: bool) {}
    }

    /// A client's request reaches the host with the path it named, and the
    /// reply, success or the reason of a failure, comes back.
    #[test]
    fn requests_are_answered() {
        let dir = test_dir("layouts");
        let socket = dir.join("s.sock");
        let host = Layouts::default();
        host.0.lock().results = vec![Ok(()), Err("disk full\nreally".to_owned())];
        sys::bind(&socket, host.clone()).unwrap();
        let ask = |file: &Path| request(sys::connect(&socket).unwrap(), file).map_err(|err| err.unwrap());
        let file = Path::new("/home/me/100% sure\nlayout");
        assert_eq!(ask(file), Ok(()));
        assert_eq!(ask(Path::new("/x")), Err("disk full really".to_owned()));
        assert_eq!(host.0.lock().paths, [file.to_owned(), PathBuf::from("/x")]);
        assert!(sys::connect(&dir.join("none.sock")).is_err());
    }

    #[test]
    fn requests_are_read() {
        assert_eq!(parse_request(b"save-layout /a%25b\n"), Some(Request::SaveLayout(PathBuf::from("/a%b"))));
        assert_eq!(parse_request(b"save-layout a\n"), None);
        assert_eq!(parse_request(b"save-layout /a"), None);
        assert_eq!(parse_request(b"load-layout /a\n"), None);
        assert_eq!(parse_request(b"list\n"), Some(Request::List));
        assert_eq!(parse_request(b"give 42\n"), Some(Request::Give(42)));
        assert_eq!(parse_request(b"give -1\n"), None);
        assert_eq!(parse_request(b"tmux 7\n"), Some(Request::Tmux(7)));
        assert_eq!(parse_request(b"back 7\n"), Some(Request::Back(7)));
        assert_eq!(parse_request(b"back x\n"), None);
        assert_eq!(parse_request(b"origin 7\n"), Some(Request::Origin(7)));
        assert_eq!(parse_request(b"origin\n"), None);
    }

    /// One pane of a program, given on the client's thread.
    #[derive(Clone)]
    pub(crate) struct OnePane(pub(crate) Arc<Mutex<Option<PaneIo<term::Terminal>>>>);

    impl Host for OnePane {
        fn save_layout(&self, _: &Path) -> Result<(), String> {
            Err("no layout here".to_owned())
        }

        fn panes(&self) -> Vec<PaneInfo> {
            let pane = self.0.lock();
            let info = |io: &PaneIo<term::Terminal>| {
                let term = io.shared.term.lock();
                let (name, title) = ("s h".to_owned(), "100% a\ntitle".to_owned());
                PaneInfo { pid: io.pty.pid(), cols: term.cols(), rows: term.rows(), name, title }
            };
            pane.iter().map(info).collect()
        }

        fn give(&self, pid: u32) -> Result<Handoff, String> {
            let mut pane = self.0.lock();
            let io = pane.as_mut().filter(|io| io.pty.pid() == pid).ok_or("no pane runs it")?;
            io.hand_over().map_err(|err| err.to_string())
        }

        fn settle(&self, _: u32, taken: bool) {
            let mut pane = self.0.lock();
            match pane.take() {
                Some(io) if taken => io.release(),
                Some(mut io) => {
                    io.resume(|| {}).unwrap();
                    *pane = Some(io);
                }
                None => {}
            }
        }
    }

    /// A holder that waits in `settle` until the test lets it go on, and
    /// tells the test what it settled.
    struct Gated {
        settled: std::sync::mpsc::Sender<bool>,
        go_on: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl Host for Gated {
        fn save_layout(&self, _: &Path) -> Result<(), String> {
            Err("no layout here".to_owned())
        }

        fn panes(&self) -> Vec<PaneInfo> {
            Vec::new()
        }

        fn give(&self, _: u32) -> Result<Handoff, String> {
            let master = std::fs::File::open("/dev/null").map_err(|err| err.to_string())?.into();
            Ok(Handoff { master, cols: 80, rows: 24, pending: Vec::new(), replay: Vec::new() })
        }

        fn settle(&self, _: u32, taken: bool) {
            let _ = self.settled.send(taken);
            let _ = self.go_on.lock().recv();
        }
    }

    /// A move asked for: the request, the pid, and what ends it.
    type Move = (&'static str, u32, std::sync::mpsc::Sender<Result<(), String>>);

    /// Tells the test of each move asked for, which ends when the test says.
    struct Moves(Mutex<std::sync::mpsc::Sender<Move>>);

    impl Moves {
        fn ask(&self, request: &'static str, pid: u32) -> Result<Moving, String> {
            let (ends, moving) = std::sync::mpsc::channel();
            let _ = self.0.lock().send((request, pid, ends));
            Ok(moving)
        }
    }

    impl Host for Moves {
        fn save_layout(&self, _: &Path) -> Result<(), String> {
            Err("no layout here".to_owned())
        }

        fn panes(&self) -> Vec<PaneInfo> {
            Vec::new()
        }

        fn give(&self, _: u32) -> Result<Handoff, String> {
            Err("no panes here".to_owned())
        }

        fn settle(&self, _: u32, _: bool) {}

        fn tmux(&self, pid: u32) -> Result<Moving, String> {
            self.ask("tmux", pid)
        }

        fn back(&self, pid: u32) -> Result<Moving, String> {
            self.ask("back", pid)
        }
    }

    /// A request for a move, into tmux or back, is answered once the move
    /// ends: `ok` once the program moved, else why not, `unanswered` if
    /// the mover went without telling. A host that cannot move refuses.
    fn answered_once_the_move_ends(
        request: &'static str,
        ask_for: fn(&Path, u32) -> Result<(), String>,
        unanswered: &str,
        refused: &str,
    ) {
        let socket = test_dir(request).join("moves.sock");
        let (asked, moves) = std::sync::mpsc::channel();
        sys::bind(&socket, Moves(Mutex::new(asked))).unwrap();
        let ask = |pid: u32| {
            let (answered, answer) = std::sync::mpsc::channel();
            let socket = socket.clone();
            std::thread::spawn(move || answered.send(ask_for(&socket, pid)));
            let (asked_as, asked_for, ends) = moves.recv_timeout(Duration::from_secs(10)).expect("the move asked for");
            assert_eq!((asked_as, asked_for), (request, pid));
            assert!(answer.recv_timeout(Duration::from_millis(200)).is_err(), "answered before the move ended");
            (ends, answer)
        };
        let answered = |answer: std::sync::mpsc::Receiver<Result<(), String>>| answer.recv_timeout(Duration::from_secs(10)).expect("an answer");
        let (ends, answer) = ask(7);
        ends.send(Ok(())).unwrap();
        assert_eq!(answered(answer), Ok(()));
        let (ends, answer) = ask(8);
        ends.send(Err("tmux ended:\nno server".to_owned())).unwrap();
        assert_eq!(answered(answer), Err("tmux ended: no server".to_owned()));
        let (ends, answer) = ask(9);
        drop(ends);
        assert_eq!(answered(answer), Err(unanswered.to_owned()));
        let refusing = test_dir(&format!("no-{request}")).join("layouts.sock");
        sys::bind(&refusing, Layouts::default()).unwrap();
        assert_eq!(ask_for(&refusing, 7), Err(refused.to_owned()));
    }

    #[test]
    fn tmux_is_answered_once_the_move_ends() {
        answered_once_the_move_ends(
            "tmux",
            client::tmux,
            "the pane went before tmux took it",
            "this process cannot run tmux in the pane of 7",
        );
    }

    #[test]
    fn back_is_answered_once_the_move_ends() {
        answered_once_the_move_ends("back", client::back, "tapust went before the program came back", "this process cannot take 7 back");
    }

    /// A relay's host, which took the program 7 from the process at its
    /// path.
    struct Origins(PathBuf);

    impl Host for Origins {
        fn save_layout(&self, _: &Path) -> Result<(), String> {
            Err("no layout here".to_owned())
        }

        fn panes(&self) -> Vec<PaneInfo> {
            Vec::new()
        }

        fn give(&self, _: u32) -> Result<Handoff, String> {
            Err("no panes here".to_owned())
        }

        fn settle(&self, _: u32, _: bool) {}

        fn origin(&self, pid: u32) -> Result<PathBuf, String> {
            if pid == 7 { Ok(self.0.clone()) } else { Err(format!("no pane runs {pid}")) }
        }
    }

    /// A relay tells where the program it holds came from, the path as it
    /// is, and a process that holds no program in tmux says so.
    #[test]
    fn origin_is_answered_with_the_path() {
        let dir = test_dir("origin");
        let path = PathBuf::from("/run/user/1000/tapust/100% sure\n\u{e9}.sock");
        sys::bind(&dir.join("relay.sock"), Origins(path.clone())).unwrap();
        assert_eq!(client::origin(&dir.join("relay.sock"), 7), Ok(path));
        assert_eq!(client::origin(&dir.join("relay.sock"), 8), Err("no pane runs 8".to_owned()));
        sys::bind(&dir.join("layouts.sock"), Layouts::default()).unwrap();
        assert_eq!(client::origin(&dir.join("layouts.sock"), 7), Err("7 is not in tmux".to_owned()));
    }

    /// The client hears `ok` before the holder lets the pane go, so a
    /// holder that ends once it let go has answered.
    #[test]
    fn a_handoff_is_answered_before_the_pane_goes() {
        let socket = test_dir("answered").join("gated.sock");
        let (settled, told) = std::sync::mpsc::channel();
        let (go_on, waiting) = std::sync::mpsc::channel();
        sys::bind(&socket, Gated { settled, go_on: Mutex::new(waiting) }).unwrap();
        let (_, taking) = client::take(&socket, 1).unwrap();
        match taking.confirm() {
            Ok(taken) => taken.started(),
            Err(err) => panic!("the holder answered before it let go: {err}"),
        }
        assert_eq!(told.recv_timeout(Duration::from_secs(10)), Ok(true));
        go_on.send(()).unwrap();
    }

    /// A client that heard `ok` and goes before it tells that the pane runs
    /// there, as one that failed to start it, leaves the pane going on with
    /// its holder and its program running.
    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs /bin/sh")]
    fn a_pane_not_started_goes_on_with_its_holder() {
        let socket = test_dir("unstarted").join("s.sock");
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "echo ready; while read x; do echo \"got $x $$\"; done"]);
        let pty = Pty::spawn_command(command, 40, 10, (8, 16), Path::new("/")).unwrap();
        let io = PaneIo::start(pty, term::Terminal::new(40, 10, 100), || {}).unwrap();
        let (pid, held) = (io.pty.pid(), io.shared.clone());
        wait_for_text(&held, "ready");
        let host = OnePane(Arc::new(Mutex::new(Some(io))));
        sys::bind(&socket, host.clone()).unwrap();
        let (handoff, taking) = client::take(&socket, pid).unwrap();
        let taken = taking.confirm().unwrap();
        // Its copy of the PTY goes with it.
        drop((handoff, taken));
        // Written through the holder, which lets go of its PTY only for good.
        if let Some(io) = &*host.0.lock() {
            io.shared.write(b"on\r");
        }
        wait_for_text(&held, &format!("got on {pid}"));
        assert!(host.0.lock().is_some(), "the holder kept the pane");
    }

    pub(crate) fn contains(bytes: &[u8], text: &str) -> bool {
        bytes.windows(text.len()).any(|w| w == text.as_bytes())
    }

    /// Waits until the terminal shows `text`.
    pub(crate) fn wait_for_text(shared: &Shared<term::Terminal>, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !contains(&shared.term.lock().replay(), text) {
            assert!(Instant::now() < deadline, "{text:?} did not come");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A process lists its pane and hands it over: a client that does not
    /// take it leaves it going on with its holder, and one that takes it
    /// goes on with the same program, from the screen it had.
    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs /bin/sh")]
    fn a_pane_is_listed_and_handed_over() {
        let socket = test_dir("handoff").join("s.sock");
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "echo ready; while read x; do echo \"got $x $$\"; done"]);
        let pty = Pty::spawn_command(command, 40, 10, (8, 16), Path::new("/")).unwrap();
        let io = PaneIo::start(pty, term::Terminal::new(40, 10, 100), || {}).unwrap();
        let pid = io.pty.pid();
        wait_for_text(&io.shared, "ready");
        let held = io.shared.clone();
        let host = OnePane(Arc::new(Mutex::new(Some(io))));
        sys::bind(&socket, host.clone()).unwrap();

        let (name, title) = ("s h".to_owned(), "100% a\ntitle".to_owned());
        assert_eq!(client::panes(&socket), Ok(vec![PaneInfo { pid, cols: 40, rows: 10, name, title }]));
        assert_eq!(client::take(&socket, pid + 1).err(), Some("no pane runs it".to_owned()));

        let (handoff, taking) = client::take(&socket, pid).unwrap();
        assert!(contains(&handoff.replay, "ready"), "the screen comes along");
        drop((handoff, taking));
        // Not taken, the pane goes on with its holder.
        held.write(b"one\r");
        wait_for_text(&held, &format!("got one {pid}"));

        let (handoff, taking) = client::take(&socket, pid).unwrap();
        assert_eq!((handoff.cols, handoff.rows), (40, 10));
        let pty = Pty::adopt(handoff.master).unwrap();
        assert_eq!(pty.pid(), pid);
        let taken = taking.confirm().unwrap();
        let mut terminal = term::Terminal::new(handoff.cols, handoff.rows, 100);
        terminal.feed(&handoff.replay);
        let mut io = PaneIo::start(pty, terminal, || {}).unwrap();
        taken.started();
        io.pty.hold();
        // The holder lets the pane go once it heard that the pane runs here.
        let deadline = Instant::now() + Duration::from_secs(10);
        while host.0.lock().is_some() {
            assert!(Instant::now() < deadline, "the holder did not let the pane go");
            std::thread::sleep(Duration::from_millis(10));
        }
        io.shared.write(&handoff.pending);
        io.shared.write(b"two\r");
        wait_for_text(&io.shared, &format!("got two {pid}"));
        assert!(contains(&io.shared.term.lock().replay(), &format!("got one {pid}")), "the screen came along");
    }
}
