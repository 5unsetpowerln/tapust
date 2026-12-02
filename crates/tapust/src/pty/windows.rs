//! The Windows PTY: a pseudoconsole (ConPTY) between two pipes and the
//! child. A reader thread feeds the output pipe to the terminal; the I/O
//! thread writes the queued input, wakes the application and watches the
//! child. When the child exits, the I/O thread closes the pseudoconsole,
//! which flushes and ends the output pipe, and reports the exit once the
//! reader has parsed everything, as the Unix PTY does.

use std::ffi::{OsStr, OsString, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use parking_lot::Mutex;
use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateEventW, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW, SetEvent,
    UpdateProcThreadAttribute, WaitForMultipleObjects,
};

use super::winargs;
use super::{ChildExit, Feed, OTHER_TERMINALS, PaneIo, Program, READ_BUFFER, Shared, found_for_gtk};

/// The variables a terminal sets for its programs, which WSL also passes in.
const TERMINAL_VARS: [&str; 4] = ["TERM", "COLORTERM", "TERM_PROGRAM", "TERM_PROGRAM_VERSION"];

/// A pseudoconsole, closed once: by the I/O thread when the child exits,
/// or by the Pty when the pane goes.
struct Console(Mutex<Option<HPCON>>);

impl Console {
    fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        if let Some(hpc) = *self.0.lock() {
            hresult(unsafe { ResizePseudoConsole(hpc, size(cols, rows)) }, "ResizePseudoConsole")?;
        }
        Ok(())
    }

    fn close(&self) {
        if let Some(hpc) = self.0.lock().take() {
            // SAFETY: a pseudoconsole that is closed only here.
            unsafe { ClosePseudoConsole(hpc) };
        }
    }
}

fn size(cols: u16, rows: u16) -> COORD {
    COORD { X: cols.min(i16::MAX as u16) as i16, Y: rows.min(i16::MAX as u16) as i16 }
}

fn hresult(hr: i32, call: &str) -> io::Result<()> {
    if hr < 0 { Err(io::Error::other(format!("{call} failed: {hr:#010x}"))) } else { Ok(()) }
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    handle.as_raw_handle() as HANDLE
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// An event that wakes a waiting thread; auto-reset unless `manual`.
fn event(manual: bool) -> io::Result<OwnedHandle> {
    // SAFETY: no attributes or name.
    let handle = unsafe { CreateEventW(std::ptr::null(), manual as i32, 0, std::ptr::null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle as _) })
}

/// The shell a pane runs when nothing names one: Windows PowerShell, as
/// Windows Terminal's default, else the command interpreter.
fn default_shell() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let powershell = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    if powershell.is_file() {
        return powershell;
    }
    std::env::var_os("ComSpec").map_or_else(|| "cmd.exe".into(), PathBuf::from)
}

/// The child's environment: tapust's, with the terminal's variables (which
/// WSL passes on), without other terminals' and with the GDK_DISABLE tapust
/// found, as a sorted CreateProcessW block.
fn environment() -> Vec<u16> {
    let mut vars: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    winargs::set_var(&mut vars, "TERM", "xterm-256color");
    winargs::set_var(&mut vars, "COLORTERM", "truecolor");
    winargs::set_var(&mut vars, "TERM_PROGRAM", "tapust");
    winargs::set_var(&mut vars, "TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
    winargs::share_with_wsl(&mut vars, &TERMINAL_VARS);
    for var in OTHER_TERMINALS {
        winargs::remove_var(&mut vars, var);
    }
    // GTK programs started in the pane get the variables tapust found.
    for (name, found) in found_for_gtk() {
        match found {
            Some(value) => winargs::set_var(&mut vars, name, value),
            None => winargs::remove_var(&mut vars, name),
        }
    }
    // `tapust --save-layout` in the pane asks this tapust.
    match crate::control::path() {
        Some(pipe) => winargs::set_var(&mut vars, crate::control::ENV, pipe),
        None => winargs::remove_var(&mut vars, crate::control::ENV),
    }
    winargs::sort(&mut vars);
    let mut block = Vec::new();
    for (name, value) in vars {
        block.extend(name.encode_wide());
        block.push(u16::from(b'='));
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

/// A pseudoconsole with a process on the other side.
pub struct Pty {
    console: Arc<Console>,
    process: OwnedHandle,
    /// Where input for the child goes.
    input: OwnedHandle,
    /// The child's output, until the reader thread takes it.
    output: Option<OwnedHandle>,
    name: String,
    started: Instant,
}

// SAFETY: HPCON is a handle value that the console's lock guards.
unsafe impl Send for Console {}
unsafe impl Sync for Console {}

impl Pty {
    /// Starts `program`: argv is quoted into a command line, a shell
    /// command is the command line itself, and the login shell is
    /// [`default_shell`].
    pub fn spawn(
        program: Program,
        _cursor_blink: bool,
        cols: u16,
        rows: u16,
        _cell: (u32, u32),
        cwd: &Path,
    ) -> io::Result<Pty> {
        let line = match program {
            Program::LoginShell => winargs::command_line(&[default_shell().to_string_lossy()]),
            Program::Argv(argv) => {
                let argv: Vec<_> = argv.iter().map(|a| a.to_string_lossy()).collect();
                winargs::command_line(&argv)
            }
            Program::ShellCommand(line) => line,
        };
        Self::spawn_line(&line, cols, rows, cwd)
    }

    /// Runs the command line `line` on a new pseudoconsole of `cols x rows`
    /// cells in `cwd`.
    pub fn spawn_line(line: &str, cols: u16, rows: u16, cwd: &Path) -> io::Result<Pty> {
        let pipe = || -> io::Result<(OwnedHandle, OwnedHandle)> {
            let (mut read, mut write): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
            // SAFETY: two out pointers, default attributes and size.
            check(unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) })?;
            // SAFETY: new handles that nothing else owns.
            Ok(unsafe { (OwnedHandle::from_raw_handle(read as _), OwnedHandle::from_raw_handle(write as _)) })
        };
        let (console_in, input) = pipe()?;
        let (output, console_out) = pipe()?;
        let mut hpc: HPCON = 0;
        // SAFETY: the pipe ends are open; the console duplicates them.
        hresult(
            unsafe { CreatePseudoConsole(size(cols, rows), raw(&console_in), raw(&console_out), 0, &mut hpc) },
            "CreatePseudoConsole",
        )?;
        let console = Arc::new(Console(Mutex::new(Some(hpc))));
        // The console holds its own ends; ours would keep the pipes open.
        drop((console_in, console_out));

        let mut list_size = 0;
        // SAFETY: a size query, which fails with the size wanted.
        unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut list_size) };
        let mut list = vec![0usize; list_size.div_ceil(size_of::<usize>())];
        let list = list.as_mut_ptr().cast::<c_void>();
        // SAFETY: a buffer of the size asked for.
        check(unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut list_size) })?;
        // SAFETY: the pseudoconsole attribute takes the HPCON value itself.
        let attached = check(unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                hpc as *const c_void,
                size_of::<HPCON>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        });
        let mut info: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // No standard handles of tapust's (a file it was started with, say):
        // the child takes the pseudoconsole's, as Windows Terminal starts it.
        info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        info.lpAttributeList = list;
        let mut command = wide(OsStr::new(line));
        let environment = environment();
        let directory = wide(cwd.as_os_str());
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let created = attached.and_then(|()| {
            // SAFETY: NUL-terminated wide strings and a sorted environment
            // block; the command line buffer is writable, as CreateProcessW wants.
            check(unsafe {
                CreateProcessW(
                    std::ptr::null(),
                    command.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                    environment.as_ptr().cast(),
                    directory.as_ptr(),
                    &info.StartupInfo,
                    &mut process,
                )
            })
        });
        // SAFETY: initialized above.
        unsafe { DeleteProcThreadAttributeList(list) };
        if let Err(err) = created {
            console.close();
            return Err(err);
        }
        let started = Instant::now();
        // SAFETY: the new process's handles, which nothing else owns.
        let (child, thread) = unsafe {
            (OwnedHandle::from_raw_handle(process.hProcess as _), OwnedHandle::from_raw_handle(process.hThread as _))
        };
        drop(thread);
        Ok(Pty { console, process: child, input, output: Some(output), name: winargs::program_name(line), started })
    }

    pub fn resize(&self, cols: u16, rows: u16, _cell: (u32, u32)) -> io::Result<()> {
        self.console.resize(cols, rows)
    }

    /// Windows does not tell which process a console's input goes to, or
    /// its directory: a split starts where the shell reported last (OSC 7).
    pub fn foreground_cwd(&self) -> Option<PathBuf> {
        None
    }

    /// The program the pane started, as Windows does not tell which one
    /// runs in the foreground.
    pub fn foreground_name(&self) -> Option<String> {
        Some(self.name.clone())
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        // Closing the pseudoconsole ends the programs attached to it.
        self.console.close();
    }
}

/// The event that wakes the I/O thread for queued input. Windows' pipes
/// do not take writes without blocking, so all input goes through the queue.
pub(super) struct Port {
    wake: OwnedHandle,
}

impl Port {
    pub(super) fn try_write(&self, _bytes: &[u8]) -> usize {
        0
    }

    pub(super) fn wake(&self) {
        // SAFETY: an event handle.
        unsafe { SetEvent(raw(&self.wake)) };
    }

    /// A console does not tell whether its program echoes what it reads.
    pub(super) fn password_input(&self) -> bool {
        false
    }
}

/// Events between the reader thread and the I/O thread.
struct Signals {
    /// The terminal changed in a way the application must hear of.
    fed: OwnedHandle,
    /// The output pipe ended and all of it is parsed (manual-reset).
    drained: OwnedHandle,
}

impl<T: Feed> PaneIo<T> {
    /// Starts the reader and I/O threads. `notify` runs on the I/O thread
    /// when the terminal becomes dirty or the process exits.
    pub fn start(mut pty: Pty, term: T, notify: impl Fn() + Send + 'static) -> io::Result<PaneIo<T>> {
        let shared = Arc::new(Shared {
            term: parking_lot::Mutex::new(term),
            dirty: AtomicBool::new(false),
            news: AtomicBool::new(false),
            want_lock: AtomicBool::new(false),
            exited: OnceLock::new(),
            pending: parking_lot::Mutex::new(std::collections::VecDeque::new()),
            port: Port { wake: event(false)? },
        });
        let signals = Arc::new(Signals { fed: event(false)?, drained: event(true)? });
        let output = pty.output.take().expect("the output pipe, taken once");
        {
            let (shared, signals) = (shared.clone(), signals.clone());
            // The reader ends when the pipe does: when the pseudoconsole closes.
            std::thread::Builder::new().name("pane-read".into()).spawn(move || read_loop(&shared, &output, &signals))?;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let input = pty.input.try_clone()?;
        let process = pty.process.try_clone()?;
        let console = pty.console.clone();
        let started = pty.started;
        let thread = {
            let (shared, stop) = (shared.clone(), stop.clone());
            std::thread::Builder::new().name("pane-io".into()).spawn(move || {
                io_loop(&shared, &stop, &input, &process, &console, &signals, started, notify)
            })?
        };
        Ok(PaneIo { pty, shared, thread: Some(thread), stop })
    }
}

fn read_loop<T: Feed>(shared: &Shared<T>, output: &OwnedHandle, signals: &Signals) {
    let mut buf = vec![0u8; READ_BUFFER];
    loop {
        let mut n = 0u32;
        // SAFETY: a buffer of its length and an out pointer; no overlapped I/O.
        let ok = unsafe { ReadFile(raw(output), buf.as_mut_ptr(), buf.len() as u32, &mut n, std::ptr::null_mut()) };
        // The pipe broke: the pseudoconsole closed, after flushing its output.
        if ok == 0 || n == 0 {
            break;
        }
        let mut term = shared.term.lock();
        term.feed(&buf[..n as usize]);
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
            // SAFETY: an event handle.
            unsafe { SetEvent(raw(&signals.fed)) };
        }
    }
    // SAFETY: an event handle.
    unsafe { SetEvent(raw(&signals.drained)) };
}

#[allow(clippy::too_many_arguments)]
fn io_loop<T>(
    shared: &Shared<T>,
    stop: &AtomicBool,
    input: &OwnedHandle,
    process: &OwnedHandle,
    console: &Console,
    signals: &Signals,
    started: Instant,
    notify: impl Fn(),
) {
    let mut scratch: Vec<u8> = Vec::new();
    // The child exited, not yet reported.
    let mut exit = None;
    while !stop.load(Ordering::Acquire) {
        // Until the child exits, its process; then the end of its output.
        let last = if exit.is_none() { raw(process) } else { raw(&signals.drained) };
        let handles = [raw(&shared.port.wake), raw(&signals.fed), last];
        // SAFETY: three handles to wait on.
        let woken = unsafe { WaitForMultipleObjects(3, handles.as_ptr(), 0, INFINITE) }.wrapping_sub(WAIT_OBJECT_0);
        if stop.load(Ordering::Acquire) {
            break;
        }
        match woken {
            0 => {
                scratch.clear();
                scratch.extend(shared.pending.lock().drain(..));
                write_all(input, &scratch);
            }
            1 => notify(),
            2 if exit.is_none() => {
                let mut code = 0u32;
                // SAFETY: the process handle and an out pointer.
                unsafe { GetExitCodeProcess(raw(process), &mut code) };
                exit = Some(ChildExit { code, runtime: started.elapsed() });
                // The pseudoconsole flushes the output and ends the pipe.
                console.close();
            }
            2 => {
                if let Some(exit) = exit.take() {
                    let _ = shared.exited.set(exit);
                    notify();
                }
                break;
            }
            _ => {
                eprintln!("tapust: cannot wait for the pane's events: {}", io::Error::last_os_error());
                break;
            }
        }
    }
}

/// Writes `bytes` to the child, dropping what a closed pipe refuses.
fn write_all(input: &OwnedHandle, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let mut n = 0u32;
        let len = bytes.len().min(u32::MAX as usize) as u32;
        // SAFETY: a buffer of `len` bytes and an out pointer; no overlapped I/O.
        if unsafe { WriteFile(raw(input), bytes.as_ptr(), len, &mut n, std::ptr::null_mut()) } == 0 || n == 0 {
            return;
        }
        bytes = &bytes[n as usize..];
    }
}
