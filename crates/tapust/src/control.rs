//! Requests from programs in the panes to the tapust running them, over a
//! Unix socket (on Windows, a named pipe) whose path the panes get in
//! TAPUST_SOCKET: `tapust --save-layout FILE` asks it to write its layout
//! there.
//!
//! A request is one line, `save-layout PATH` with an absolute path escaped
//! as in the layout file; the reply is `ok` or `error REASON`.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use gtk::glib;

use crate::layout;

pub use sys::{listen, remove};

/// The variable that gives the panes the socket.
pub const ENV: &str = "TAPUST_SOCKET";

static PATH: OnceLock<PathBuf> = OnceLock::new();

/// The socket's path once tapust listens, for the panes' environment.
pub fn path() -> Option<&'static Path> {
    PATH.get().map(PathBuf::as_path)
}

/// Reads one request from `stream` and writes the reply; `save` writes the
/// layout to the path it names.
fn serve(stream: impl Read + Write, save: impl FnOnce(&Path) -> Result<(), String>) {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    let reply = match reader.read_until(b'\n', &mut line) {
        Ok(_) => match parse_request(&line) {
            Some(path) => save(&path),
            None => Err("unknown request".to_owned()),
        },
        Err(err) => Err(err.to_string()),
    };
    let reply = match reply {
        Ok(()) => "ok\n".to_owned(),
        Err(err) => format!("error {}\n", err.replace('\n', " ")),
    };
    let _ = reader.get_mut().write_all(reply.as_bytes());
}

fn parse_request(line: &[u8]) -> Option<PathBuf> {
    let path = line.strip_suffix(b"\n")?.strip_prefix(b"save-layout ")?;
    let path = layout::path_from_bytes(layout::decode(path)?)?;
    path.is_absolute().then_some(path)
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

#[cfg(unix)]
mod sys {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::time::Duration;

    use super::{PATH, glib, path, serve};

    /// Listens at $XDG_RUNTIME_DIR/tapust/PID.sock on the main loop; `save`
    /// writes the layout to a path.
    pub fn listen(save: impl Fn(&Path) -> Result<(), String> + 'static) -> Result<(), String> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
        let dir = Path::new(&runtime).join("tapust");
        let path = dir.join(format!("{}.sock", std::process::id()));
        let fail = |err: std::io::Error| format!("cannot listen at {}: {err}", path.display());
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(fail)?;
        // One left by an earlier process with this id.
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).map_err(fail)?;
        listener.set_nonblocking(true).map_err(fail)?;
        glib::unix_fd_add_local(listener.as_raw_fd(), glib::IOCondition::IN, move |_, _| {
            while let Ok((stream, _)) = listener.accept() {
                // A client that does not send its request within a second is
                // dropped, so that the main loop goes on.
                let timeout = Some(Duration::from_secs(1));
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(timeout);
                let _ = stream.set_write_timeout(timeout);
                serve(&stream, &save);
            }
            glib::ControlFlow::Continue
        });
        let _ = PATH.set(path);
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
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        Ok(stream)
    }
}

#[cfg(windows)]
mod sys {
    use std::cell::RefCell;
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

    use super::{PATH, glib, serve};

    type Save = Box<dyn Fn(&Path) -> Result<(), String>>;

    thread_local! {
        /// What writes the layout, on the main thread.
        static SAVE: RefCell<Option<Save>> = const { RefCell::new(None) };
    }

    /// Listens at \\.\pipe\tapust-PID on a thread of its own, which has
    /// each request saved on the main loop; `save` writes the layout to a
    /// path.
    pub fn listen(save: impl Fn(&Path) -> Result<(), String> + 'static) -> Result<(), String> {
        let name = format!(r"\\.\pipe\tapust-{}", std::process::id());
        let fail = |err: std::io::Error| format!("cannot listen at {name}: {err}");
        let wide: Vec<u16> = std::ffi::OsStr::new(&name).encode_wide().chain([0]).collect();
        let first = instance(&wide).map_err(fail)?;
        SAVE.with_borrow_mut(|s| *s = Some(Box::new(save)));
        let context = glib::MainContext::default();
        let accept = move || {
            let mut next = Some(first);
            // Each client gets an instance of the pipe; the next one is made
            // once it is answered.
            while let Some(pipe) = next.take().or_else(|| instance(&wide).ok()) {
                if connected(&pipe) {
                    serve(&pipe, |path| on_main_loop(&context, path));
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

    /// Saves to `path` on the main thread, which has the windows.
    fn on_main_loop(context: &glib::MainContext, path: &Path) -> Result<(), String> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let path = path.to_owned();
        context.invoke(move || {
            let saved = SAVE.with_borrow(|save| match save {
                Some(save) => save(&path),
                None => Err("tapust is ending".to_owned()),
            });
            let _ = sender.send(saved);
        });
        receiver.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| Err("tapust did not answer".to_owned()))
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
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    /// A client's request reaches `serve` with the path it named, and the
    /// reply, success or the reason of a failure, comes back.
    #[test]
    fn requests_are_answered() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-control");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("s.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let asked = std::cell::RefCell::new(Vec::new());
            for result in [Ok(()), Err("disk full\nreally".to_owned())] {
                let (stream, _) = listener.accept().unwrap();
                serve(&stream, |path: &Path| {
                    asked.borrow_mut().push(path.to_owned());
                    result.clone()
                });
            }
            asked.into_inner()
        });
        let ask = |file: &Path| request(sys::connect(&socket).unwrap(), file).map_err(|err| err.unwrap());
        let file = Path::new("/home/me/100% sure\nlayout");
        assert_eq!(ask(file), Ok(()));
        assert_eq!(ask(Path::new("/x")), Err("disk full really".to_owned()));
        assert_eq!(server.join().unwrap(), [file.to_owned(), PathBuf::from("/x")]);
        assert!(sys::connect(&dir.join("none.sock")).is_err());
    }

    #[test]
    fn requests_name_an_absolute_path() {
        assert_eq!(parse_request(b"save-layout /a%25b\n"), Some(PathBuf::from("/a%b")));
        assert_eq!(parse_request(b"save-layout a\n"), None);
        assert_eq!(parse_request(b"save-layout /a"), None);
        assert_eq!(parse_request(b"load-layout /a\n"), None);
    }
}
