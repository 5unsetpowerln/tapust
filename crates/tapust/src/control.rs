//! Requests to the tapust running the panes, over a Unix socket (on
//! Windows, a named pipe) whose path the panes get in TAPUST_SOCKET:
//! `tapust --save-layout FILE` asks it to write its layout there. The
//! socket is $XDG_RUNTIME_DIR/tapust/PID.sock, or on Windows the pipe
//! \\.\pipe\tapust\PID, where the user's other processes find it too: it
//! lists tapust's panes and hands one over to another process, which goes
//! on with its program.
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
//!   On Windows the line goes on with the values of the copies of the
//!   pane's handles that the holder made in the client: the pseudoconsole's
//!   input and output pipes, its signal pipe, reference and conhost process,
//!   and the program's process.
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
    fn panes(&self) -> Vec<PaneInfo>;
    /// Stops the pane running `pid` for another process.
    fn give(&self, pid: u32) -> Result<Handoff, String>;
    /// Ends the handoff of the pane running `pid`: taken, the pane goes
    /// without hanging up its program; else it goes on. It is taken once
    /// the client was answered and runs the pane, so a process may end once
    /// it let go.
    fn settle(&self, pid: u32, taken: bool);
    /// Runs tmux in the pane running `pid`, as if it had been started
    /// there, which moves the pane's program into the session it makes.
    fn tmux(&self, pid: u32) -> Result<Moving, String> {
        Err(format!("this process cannot run tmux in the pane of {pid}"))
    }
    /// Takes the program `pid` back from tmux, into the pane it came from
    /// if that still shows tmux, or else into a new tab.
    fn back(&self, pid: u32) -> Result<Moving, String> {
        Err(format!("this process cannot take {pid} back"))
    }
    /// The socket of the process that the relay holding the program `pid`
    /// took it from.
    fn origin(&self, pid: u32) -> Result<PathBuf, String> {
        Err(format!("{pid} is not in tmux"))
    }
}

/// Tells once whether a program moved, into tmux or back, or why not.
pub type Moving = std::sync::mpsc::Receiver<Result<(), String>>;

/// A pane as `list` gives it.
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
pub fn listen_threaded(host: impl Host + Send + Sync + 'static) -> Result<(), String> {
    sys::listen(host)
}

/// Answers the clients of a socket at `path` with `host`, as `listen` does.
#[cfg(test)]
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

    fn panes(&self) -> Vec<PaneInfo> {
        on_main_thread(|host| Ok(host.panes())).unwrap_or_default()
    }

    fn give(&self, pid: u32) -> Result<Handoff, String> {
        let given = on_main_thread(move |host| host.give(pid));
        if given.is_err() {
            // A pane the main thread stopped after the wait goes on.
            self.settle(pid, false);
        }
        given
    }

    fn settle(&self, pid: u32, taken: bool) {
        let _ = on_main_thread(move |host| {
            host.settle(pid, taken);
            Ok(())
        });
    }

    fn tmux(&self, pid: u32) -> Result<Moving, String> {
        on_main_thread(move |host| host.tmux(pid))
    }

    fn back(&self, pid: u32) -> Result<Moving, String> {
        on_main_thread(move |host| host.back(pid))
    }

    fn origin(&self, pid: u32) -> Result<PathBuf, String> {
        on_main_thread(move |host| host.origin(pid))
    }
}

/// What a request asks.
#[derive(Debug, PartialEq, Eq)]
enum Request {
    SaveLayout(PathBuf),
    List,
    Give(u32),
    Tmux(u32),
    Back(u32),
    Origin(u32),
}

fn parse_request(line: &[u8]) -> Option<Request> {
    let line = line.strip_suffix(b"\n")?;
    if let Some(path) = line.strip_prefix(b"save-layout ") {
        let path = layout::path_from_bytes(layout::decode(path)?)?;
        return path.is_absolute().then_some(Request::SaveLayout(path));
    }
    if line == b"list" {
        return Some(Request::List);
    }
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
        Ok(Request::List) => list(stream, host),
        Ok(Request::Give(pid)) => give(stream, host, pid),
        // A move takes its time on this thread, not on the host's.
        Ok(Request::Tmux(pid)) => answer(stream, awaited(host.tmux(pid), "the pane went before tmux took it")),
        Ok(Request::Back(pid)) => answer(stream, awaited(host.back(pid), "tapust went before the program came back")),
        Ok(Request::Origin(pid)) => answer_path(stream, host.origin(pid)),
        Err(err) => answer(stream, Err(err)),
    }
}

/// Where a test's processes have their pipes, instead of \\.\pipe\tapust.
#[cfg(all(test, windows))]
pub(crate) const TEST_PIPES: &str = "TAPUST_TEST_PIPES";

/// Answers `list` with the panes of `host`.
fn list(mut stream: &sys::Stream, host: &dyn Host) {
    let mut out = b"ok\n".to_vec();
    for pane in host.panes() {
        out.extend(pane.line());
    }
    let _ = stream.write_all(&out);
}

/// Answers `give PID`: the pane's PTY master and state, then `ok` once the
/// client took them. The pane goes once the client started it.
fn give(stream: &sys::Stream, host: &dyn Host, pid: u32) {
    let Handoff { master, cols, rows, pending, replay } = match host.give(pid) {
        Ok(handoff) => handoff,
        Err(err) => return answer(stream, Err(err)),
    };
    let header = format!("ok {cols} {rows} {} {}", pending.len(), replay.len());
    // The client gets copies of its own: ours go once sent.
    let sent = sys::send_master(stream, &header, master).and_then(|()| {
        let mut writer = stream;
        writer.write_all(&pending)?;
        writer.write_all(&replay)
    });
    let _ = stream.set_read_timeout(Some(sys::TAKING));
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

/// Waits for the end of a move, into tmux or back: `unanswered` if the
/// mover went without telling.
fn awaited(moving: Result<Moving, String>, unanswered: &str) -> Result<(), String> {
    moving?.recv().unwrap_or_else(|_| Err(unanswered.to_owned()))
}

/// Writes `ok PATH`, the path escaped as in the layout file, or `error
/// REASON`.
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
pub mod client {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::path::{Path, PathBuf};

    use super::{Handoff, PaneInfo, sys};
    use crate::layout;

    /// Where each process that holds panes has its socket:
    /// $XDG_RUNTIME_DIR/tapust, or on Windows \\.\pipe\tapust.
    pub fn dir() -> Result<PathBuf, String> {
        sys::dir()
    }

    /// The sockets in `dir`.
    pub fn sockets_in(dir: &Path) -> Vec<PathBuf> {
        sys::sockets_in(dir)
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
    pub struct Taking(sys::Stream);

    /// A pane its holder stopped for good, which it goes on with if this is
    /// dropped before `started`.
    pub struct Taken(sys::Stream);

    /// Asks the process at `socket` for its pane running `pid`: its PTY and
    /// state, which are the caller's to make ready before `confirm`.
    pub fn take(socket: &Path, pid: u32) -> Result<(Handoff, Taking), String> {
        let fail = |err: std::io::Error| format!("cannot take {pid} from {}: {err}", socket.display());
        let mut stream = sys::connect(socket).map_err(fail)?;
        stream.write_all(format!("give {pid}\n").as_bytes()).map_err(fail)?;
        let (first, sent) = sys::recv_first(&stream).map_err(fail)?;
        let mut reader = BufReader::new(std::io::Cursor::new(first).chain(&stream));
        let mut line = Vec::new();
        reader.read_until(b'\n', &mut line).map_err(fail)?;
        let header = std::str::from_utf8(&line).ok().and_then(|l| l.strip_suffix('\n')?.strip_prefix("ok "));
        let Some(header) = header else { return Err(refusal(&line)) };
        let mut fields = header.split(' ');
        let mut next = || fields.next().and_then(|field| field.parse::<usize>().ok());
        let (Some(cols), Some(rows), Some(pending), Some(replay)) = (next(), next(), next(), next()) else {
            return Err(format!("{} answered {header:?}", socket.display()));
        };
        let master = sys::master_from(sent, fields).ok_or_else(|| format!("{} sent no PTY", socket.display()))?;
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

}

#[cfg(unix)]
mod sys {
    use std::io::Write;
    use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use super::{Host, PATH, path, serve};
    use crate::pty::Master;

    pub type Stream = UnixStream;

    /// How long a client may take to send its request.
    const REQUEST: Duration = Duration::from_secs(1);
    /// How long a pane given waits for its taker, and the taker for answers.
    pub(super) const TAKING: Duration = Duration::from_secs(10);

    /// $XDG_RUNTIME_DIR/tapust, where each process has its socket.
    pub(super) fn dir() -> Result<PathBuf, String> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
        Ok(Path::new(&runtime).join("tapust"))
    }

    /// The sockets in `dir`.
    pub(super) fn sockets_in(dir: &Path) -> Vec<PathBuf> {
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
        let mut sockets: Vec<PathBuf> =
            entries.map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|ext| ext == "sock")).collect();
        sockets.sort();
        sockets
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

    /// Sends the line `header` with a copy of `master`.
    pub(super) fn send_master(stream: &UnixStream, header: &str, master: Master) -> std::io::Result<()> {
        send_with_fd(stream, format!("{header}\n").as_bytes(), master.as_fd())
    }

    /// The PTY master sent with the header, whose fields say nothing more.
    pub(super) fn master_from(sent: Option<Master>, _: std::str::Split<'_, char>) -> Option<Master> {
        sent
    }

    /// Reads what came first, with the fd sent with it.
    pub(super) fn recv_first(stream: &UnixStream) -> std::io::Result<(Vec<u8>, Option<OwnedFd>)> {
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
    use std::io::{self, Read, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND,
        ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE,
        GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_TYPE_PIPE, FlushFileBuffers, GetFileType,
        OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, GetProcessId, INFINITE, OpenProcess, PROCESS_DUP_HANDLE, WaitForSingleObject,
    };

    use super::{Host, PATH, serve};
    use crate::pty::Master;

    /// How long a client may take to send its request.
    const REQUEST: Duration = Duration::from_secs(1);
    /// How long a pane given waits for its taker, and the taker for answers.
    pub(super) const TAKING: Duration = Duration::from_secs(10);

    /// One end of a pipe, whose reads and writes give up after their
    /// timeouts as a socket's do: they are overlapped, and cancelled then.
    pub struct Stream {
        pipe: OwnedHandle,
        /// In milliseconds, INFINITE for none.
        read_timeout: AtomicU32,
        write_timeout: AtomicU32,
    }

    impl Stream {
        fn new(pipe: OwnedHandle) -> Stream {
            Stream { pipe, read_timeout: AtomicU32::new(INFINITE), write_timeout: AtomicU32::new(INFINITE) }
        }

        pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.read_timeout.store(millis(timeout), Ordering::Relaxed);
            Ok(())
        }

        fn set_write_timeout(&self, timeout: Option<Duration>) {
            self.write_timeout.store(millis(timeout), Ordering::Relaxed);
        }

        fn raw(&self) -> HANDLE {
            self.pipe.as_raw_handle() as HANDLE
        }

        /// Reads into or writes from the `len` bytes at `buf`, giving up after
        /// `timeout` milliseconds.
        fn transfer(&self, write: bool, buf: *mut u8, len: usize, timeout: u32) -> io::Result<usize> {
            let len = u32::try_from(len).unwrap_or(u32::MAX);
            let event = event()?;
            // SAFETY: plain data, which zeroes make an operation to start.
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event.as_raw_handle() as HANDLE;
            // SAFETY: a buffer of `len` bytes and an OVERLAPPED, which outlive
            // the operation: GetOverlappedResult below waits for its end.
            let started = unsafe {
                if write {
                    WriteFile(self.raw(), buf, len, std::ptr::null_mut(), &mut overlapped)
                } else {
                    ReadFile(self.raw(), buf, len, std::ptr::null_mut(), &mut overlapped)
                }
            };
            if started == 0 {
                // SAFETY: reads the calling thread's last error.
                let err = unsafe { GetLastError() };
                if err != ERROR_IO_PENDING {
                    return Err(io::Error::from_raw_os_error(err as i32));
                }
                // SAFETY: the operation's event, and the operation to cancel.
                if unsafe { WaitForSingleObject(overlapped.hEvent, timeout) } != WAIT_OBJECT_0 {
                    unsafe { CancelIoEx(self.raw(), &overlapped) };
                }
            }
            let mut n = 0u32;
            // SAFETY: the operation started above, waited for to its end.
            if unsafe { GetOverlappedResult(self.raw(), &overlapped, &mut n, 1) } == 0 {
                // SAFETY: reads the calling thread's last error.
                return Err(match unsafe { GetLastError() } {
                    ERROR_OPERATION_ABORTED => io::ErrorKind::TimedOut.into(),
                    err => io::Error::from_raw_os_error(err as i32),
                });
            }
            Ok(n as usize)
        }
    }

    fn millis(timeout: Option<Duration>) -> u32 {
        timeout.map_or(INFINITE, |timeout| u32::try_from(timeout.as_millis()).unwrap_or(INFINITE - 1))
    }

    /// A manual-reset event to wait for an operation with.
    fn event() -> io::Result<OwnedHandle> {
        // SAFETY: no name and the default security.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new handle that nothing else owns.
        Ok(unsafe { OwnedHandle::from_raw_handle(event as RawHandle) })
    }

    impl Read for &Stream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.transfer(false, buf.as_mut_ptr(), buf.len(), self.read_timeout.load(Ordering::Relaxed)) {
                // The other end went: the end of what it sent.
                Err(err) if err.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => Ok(0),
                read => read,
            }
        }
    }

    impl Write for &Stream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.transfer(true, buf.as_ptr().cast_mut(), buf.len(), self.write_timeout.load(Ordering::Relaxed))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Read for Stream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            (&*self).read(buf)
        }
    }

    impl Write for Stream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            (&*self).write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// \\.\pipe\tapust, under which each process has its pipe; in a test,
    /// those that the test names, for the processes it starts.
    pub(super) fn dir() -> Result<PathBuf, String> {
        #[cfg(test)]
        if let Some(dir) = std::env::var_os(super::TEST_PIPES) {
            return Ok(PathBuf::from(dir));
        }
        Ok(PathBuf::from(r"\\.\pipe\tapust"))
    }

    /// The pipes under `dir`.
    pub(super) fn sockets_in(dir: &Path) -> Vec<PathBuf> {
        let root = Path::new(r"\\.\pipe\");
        let entries = std::fs::read_dir(root).into_iter().flatten().flatten();
        let mut pipes: Vec<PathBuf> =
            entries.map(|entry| root.join(entry.file_name())).filter(|pipe| pipe.parent() == Some(dir)).collect();
        pipes.sort();
        pipes
    }

    /// Listens at \\.\pipe\tapust\PID.
    pub fn listen(host: impl Host + Send + Sync + 'static) -> Result<(), String> {
        let path = dir()?.join(std::process::id().to_string());
        let fail = |err: io::Error| format!("cannot listen at {}: {err}", path.display());
        bind(&path, host).map_err(fail)?;
        let _ = PATH.set(path);
        Ok(())
    }

    /// Answers the clients of a pipe at `path` with `host`, each on a thread
    /// of its own: a pane given waits for its taker without keeping the
    /// others waiting.
    pub(super) fn bind(path: &Path, host: impl Host + Send + Sync + 'static) -> io::Result<()> {
        let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // The first instance fails if another process has the name.
        let first = instance(&name, FILE_FLAG_FIRST_PIPE_INSTANCE)?;
        let host = Arc::new(host);
        let accept = move || {
            let mut next = Some(first);
            // Each client gets an instance of the pipe; the next one is made
            // as soon as one has its client.
            while let Some(pipe) = next.take().or_else(|| instance(&name, 0).ok()) {
                if !connected(&pipe) {
                    continue;
                }
                let stream = Stream::new(pipe);
                // A client that does not send its request within a second is dropped.
                let _ = stream.set_read_timeout(Some(REQUEST));
                stream.set_write_timeout(Some(TAKING));
                let host = host.clone();
                let client = std::thread::Builder::new().name("control-client".into());
                let _ = client.spawn(move || {
                    serve(&stream, &*host);
                    // The client reads the answer to its end before the pipe goes.
                    // SAFETY: the pipe's own handle.
                    unsafe { FlushFileBuffers(stream.raw()) };
                });
            }
        };
        std::thread::Builder::new().name("control".into()).spawn(accept)?;
        Ok(())
    }

    fn instance(name: &[u16], first: u32) -> io::Result<OwnedHandle> {
        // SAFETY: a NUL-terminated name and no security attributes (the
        // default: only this user and the system can write to the pipe).
        let handle = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | first,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                1 << 16,
                1 << 16,
                0,
                std::ptr::null(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new handle that nothing else owns.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) })
    }

    /// Waits for a client of `pipe`.
    fn connected(pipe: &OwnedHandle) -> bool {
        let Ok(event) = event() else { return false };
        let handle = pipe.as_raw_handle() as HANDLE;
        // SAFETY: plain data, which zeroes make an operation to start.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = event.as_raw_handle() as HANDLE;
        // SAFETY: the pipe's own handle, and an OVERLAPPED that outlives the
        // wait below.
        if unsafe { ConnectNamedPipe(handle, &mut overlapped) } != 0 {
            return true;
        }
        // SAFETY: reads the calling thread's last error.
        match unsafe { GetLastError() } {
            // A client that came between the pipe's making and the wait.
            ERROR_PIPE_CONNECTED => true,
            ERROR_IO_PENDING => {
                let mut n = 0u32;
                // SAFETY: the connection started above, waited for to its end.
                unsafe { GetOverlappedResult(handle, &overlapped, &mut n, 1) != 0 }
            }
            _ => false,
        }
    }

    /// The pipe goes with the process.
    pub fn remove() {}

    /// Opens the pipe, which is briefly missing or busy while tapust answers
    /// another client.
    pub(super) fn connect(pipe: &Path) -> io::Result<Stream> {
        let name: Vec<u16> = pipe.as_os_str().encode_wide().chain([0]).collect();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            // SAFETY: a NUL-terminated name; the holder may tell who this
            // process is, but not act as it.
            let handle = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    std::ptr::null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                // SAFETY: a new handle that nothing else owns.
                let stream = Stream::new(unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) });
                stream.set_read_timeout(Some(TAKING))?;
                return Ok(stream);
            }
            let err = io::Error::last_os_error();
            let again = matches!(err.raw_os_error().map(|code| code as u32), Some(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY));
            if !again || Instant::now() >= deadline {
                return Err(err);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Sends the line `header` with the values of the copies of `master`'s
    /// handles that this process makes in the client, which owns them then.
    pub(super) fn send_master(stream: &Stream, header: &str, master: Master) -> io::Result<()> {
        let mut client = 0u32;
        // SAFETY: the pipe's own handle, and an out pointer.
        if unsafe { GetNamedPipeClientProcessId(stream.raw(), &mut client) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a process id, opened only to copy handles into.
        let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, client) };
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new handle that nothing else owns.
        let process = unsafe { OwnedHandle::from_raw_handle(process as RawHandle) };
        let mut copies = Vec::new();
        for handle in master.handles() {
            match copy_into(&process, handle) {
                Ok(copy) => copies.push(copy),
                Err(err) => {
                    close_in(&process, &copies);
                    return Err(err);
                }
            }
        }
        let values: Vec<String> = copies.iter().map(|&copy| (copy as usize).to_string()).collect();
        let mut writer = stream;
        let sent = writer.write_all(format!("{header} {}\n", values.join(" ")).as_bytes());
        if sent.is_err() {
            close_in(&process, &copies);
        }
        sent
    }

    /// A copy of `handle` in `process`: its value there.
    fn copy_into(process: &OwnedHandle, handle: &OwnedHandle) -> io::Result<HANDLE> {
        let mut copy: HANDLE = std::ptr::null_mut();
        // SAFETY: a handle of this process, the process to copy it into, and
        // an out pointer.
        let copied = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                handle.as_raw_handle() as HANDLE,
                process.as_raw_handle() as HANDLE,
                &mut copy,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if copied == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(copy)
    }

    /// Closes the copies made in `process` for a client that did not get them.
    fn close_in(process: &OwnedHandle, copies: &[HANDLE]) {
        for &copy in copies {
            // SAFETY: a handle this process made in the client, closed there.
            unsafe {
                DuplicateHandle(
                    process.as_raw_handle() as HANDLE,
                    copy,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    0,
                    0,
                    DUPLICATE_CLOSE_SOURCE,
                )
            };
        }
    }

    /// Nothing comes before the header, which carries the handles.
    pub(super) fn recv_first(_: &Stream) -> io::Result<(Vec<u8>, Option<Master>)> {
        Ok((Vec::new(), None))
    }

    /// The handles whose values end the header, which the holder copied into
    /// this process. They are taken as this process's own only if the pipes
    /// are pipes and the processes processes.
    pub(super) fn master_from(_: Option<Master>, mut fields: std::str::Split<'_, char>) -> Option<Master> {
        let mut values = [0usize; 6];
        for value in &mut values {
            *value = fields.next()?.parse().ok()?;
        }
        let handles = values.map(|value| value as HANDLE);
        let [input, output, signal, _, conhost, process] = handles;
        // SAFETY: queries, which fail on what is not such a handle.
        let pipes = [input, output, signal].iter().all(|&pipe| unsafe { GetFileType(pipe) } == FILE_TYPE_PIPE);
        let processes = [conhost, process].iter().all(|&process| unsafe { GetProcessId(process) } != 0);
        if !pipes || !processes || fields.next().is_some() {
            return None;
        }
        // SAFETY: the copies the holder made for this process, owned from here.
        Some(Master::from_handles(handles.map(|handle| unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) })))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use parking_lot::Mutex;

    use super::*;
    use crate::pty::{PaneIo, Pty, Shared};

    /// A directory of its own for each test's socket.
    #[cfg(unix)]
    fn test_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-control").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Where each test's pipes go, which no other test run has.
    #[cfg(windows)]
    fn test_dir(name: &str) -> PathBuf {
        PathBuf::from(format!(r"\\.\pipe\tapust-test-{}\control\{name}", std::process::id()))
    }

    /// An absolute path to name in a request.
    fn absolute(path: &str) -> PathBuf {
        if cfg!(windows) { PathBuf::from(format!("C:{}", path.replace('/', "\\"))) } else { PathBuf::from(path) }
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
        let file = absolute("/home/me/100% sure\nlayout");
        assert_eq!(ask(&file), Ok(()));
        assert_eq!(ask(&absolute("/x")), Err("disk full really".to_owned()));
        assert_eq!(host.0.lock().paths, [file, absolute("/x")]);
        assert!(sys::connect(&dir.join("none.sock")).is_err());
    }

    #[test]
    fn requests_are_read() {
        let mut line = b"save-layout ".to_vec();
        layout::encode(layout::path_bytes(&absolute("/a%b")).unwrap(), &mut line);
        line.push(b'\n');
        assert_eq!(parse_request(&line), Some(Request::SaveLayout(absolute("/a%b"))));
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
            Ok(Handoff { master: no_pane(), cols: 80, rows: 24, pending: Vec::new(), replay: Vec::new() })
        }

        fn settle(&self, _: u32, taken: bool) {
            let _ = self.settled.send(taken);
            let _ = self.go_on.lock().recv();
        }
    }

    /// What a holder sends for a pane, of no pane.
    #[cfg(unix)]
    fn no_pane() -> crate::pty::Master {
        std::fs::File::open("/dev/null").unwrap().into()
    }

    /// What a holder sends for a pane, of no pane: pipes for the pipes and
    /// this process for the processes.
    #[cfg(windows)]
    fn no_pane() -> crate::pty::Master {
        use std::os::windows::io::OwnedHandle;
        let (reader, writer) = std::io::pipe().unwrap();
        let (signal, reference) = std::io::pipe().unwrap();
        let process = || {
            use std::os::windows::io::FromRawHandle;
            use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
            // SAFETY: this process's id, opened to be queried.
            let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, std::process::id()) };
            assert!(!handle.is_null(), "this process opened");
            // SAFETY: a new handle that nothing else owns.
            unsafe { OwnedHandle::from_raw_handle(handle as _) }
        };
        crate::pty::Master::from_handles([reader.into(), writer.into(), signal.into(), reference.into(), process(), process()])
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

    /// A pane of a shell that says `ready`, then answers each line it reads
    /// with `got LINE PID`, its own pid.
    pub(crate) fn echoing_pane(cols: u16, rows: u16) -> PaneIo<term::Terminal> {
        #[cfg(unix)]
        let pty = {
            let mut command = std::process::Command::new("/bin/sh");
            command.args(["-c", "echo ready; while read x; do echo \"got $x $$\"; done"]);
            Pty::spawn_command(command, cols, rows, (8, 16), Path::new("/")).unwrap()
        };
        #[cfg(windows)]
        let pty = {
            let line = "powershell.exe -NoLogo -NoProfile -Command \"'ready'; while ($true) { $x = Read-Host; 'got ' + $x + ' ' + $PID }\"";
            Pty::spawn_line(line, cols, rows, Path::new(r"C:\")).unwrap()
        };
        PaneIo::start(pty, term::Terminal::new(cols, rows, 100), || {}).unwrap()
    }

    /// A client that heard `ok` and goes before it tells that the pane runs
    /// there, as one that failed to start it, leaves the pane going on with
    /// its holder and its program running.
    #[test]
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs a shell")]
    fn a_pane_not_started_goes_on_with_its_holder() {
        let socket = test_dir("unstarted").join("s.sock");
        let io = echoing_pane(40, 10);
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
    #[cfg_attr(not(feature = "external-tests"), ignore = "runs a shell")]
    fn a_pane_is_listed_and_handed_over() {
        let socket = test_dir("handoff").join("s.sock");
        let io = echoing_pane(40, 10);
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
