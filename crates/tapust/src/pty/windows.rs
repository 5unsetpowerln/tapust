//! The Windows PTY: a pseudoconsole (ConPTY) between two pipes and the
//! child. A reader thread feeds the output pipe to the terminal; the I/O
//! thread writes the queued input, wakes the application and watches the
//! child. When the child exits, the I/O thread closes the pseudoconsole,
//! which flushes and ends the output pipe, and reports the exit once the
//! reader has parsed everything, as the Unix PTY does.
//!
//! A pane goes to another holder as the Unix one does: the session's pipes,
//! its three handles (the signal pipe, the reference and the conhost
//! process, which kernel32's HPCON points at in this order) and the
//! program's process are copied for it, and this process lets go of its
//! own copies without closing the pseudoconsole, which would end the
//! program.

use std::borrow::Borrow;
use std::ffi::{OsStr, OsString, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows_sys::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType, ReadFile, WriteFile};
use windows_sys::Win32::System::Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole};
use windows_sys::Win32::System::IO::CancelSynchronousIo;
use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapAlloc, HeapFree};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateEventW, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess, GetProcessId, INFINITE,
    InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, PROCESS_NAME_WIN32,
    QueryFullProcessImageNameW, STARTF_USESTDHANDLES, STARTUPINFOEXW, SetEvent, UpdateProcThreadAttribute,
    WaitForMultipleObjects,
};

use super::winargs;
use super::{ChildExit, Feed, OTHER_TERMINALS, PaneIo, Program, READ_BUFFER, Shared};

/// The variables a terminal sets for its programs, which WSL also passes in.
const TERMINAL_VARS: [&str; 4] = ["TERM", "COLORTERM", "TERM_PROGRAM", "TERM_PROGRAM_VERSION"];

/// A pseudoconsole, closed or let go once: closed by the I/O thread when
/// the child exits, or by the Pty when the pane goes; let go for another
/// holder.
struct Console(Mutex<Option<Session>>);

/// The HPCON CreatePseudoConsole made, or a block of the three handles of
/// a session another process made, laid out as kernel32's HPCON is.
struct Session {
    hpc: HPCON,
    /// The block is this process's own, from the process heap, as kernel32
    /// allocates its own.
    adopted: bool,
    /// Closing it ends the session: not until `hold` for one adopted, which
    /// its first holder goes on with if this process lets it go.
    owned: bool,
}

impl Session {
    /// The signal pipe, the reference and the conhost process.
    fn handles(&self) -> [HANDLE; 3] {
        // SAFETY: an HPCON points at these three, as W-369's layout has it.
        unsafe { *(self.hpc as *const [HANDLE; 3]) }
    }

    /// Closes this process's copies of the session's handles, which leaves
    /// the session to the holders of the others.
    fn forget(self) {
        for handle in self.handles() {
            // SAFETY: the session's own handles, closed only here.
            unsafe { CloseHandle(handle) };
        }
        if self.adopted {
            // SAFETY: the block `Pty::adopt` allocated from the process heap.
            unsafe { HeapFree(GetProcessHeap(), 0, self.hpc as *const c_void) };
        }
    }
}

impl Console {
    fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        if let Some(session) = &*self.0.lock() {
            hresult(unsafe { ResizePseudoConsole(session.hpc, size(cols, rows)) }, "ResizePseudoConsole")?;
        }
        Ok(())
    }

    /// Ends the session if it is this process's, else lets it go.
    fn close(&self) {
        let Some(session) = self.0.lock().take() else { return };
        if session.owned {
            // SAFETY: a pseudoconsole that is closed only here.
            unsafe { ClosePseudoConsole(session.hpc) };
        } else {
            session.forget();
        }
    }

    /// Lets the session go without ending it, for a holder with copies of
    /// its handles.
    fn forget(&self) {
        if let Some(session) = self.0.lock().take() {
            session.forget();
        }
    }

    fn hold(&self) {
        if let Some(session) = &mut *self.0.lock() {
            session.owned = true;
        }
    }

    fn owned(&self) -> bool {
        self.0.lock().as_ref().is_some_and(|session| session.owned)
    }

    /// Copies of the session's three handles, which must be a pipe, anything
    /// and a process, as kernel32 lays its HPCON out.
    fn copies(&self) -> io::Result<[OwnedHandle; 3]> {
        let guard = self.0.lock();
        let session = guard.as_ref().ok_or_else(|| io::Error::other("the pseudoconsole is closed"))?;
        let [signal, reference, conhost] = session.handles();
        // SAFETY: handle queries, which fail on what is not a handle.
        if unsafe { GetFileType(signal) } != FILE_TYPE_PIPE || unsafe { GetProcessId(conhost) } == 0 {
            return Err(io::Error::other("this Windows lays its pseudoconsoles out otherwise"));
        }
        Ok([duplicate(signal)?, duplicate(reference)?, duplicate(conhost)?])
    }
}

/// A copy of `handle` in this process.
fn duplicate(handle: HANDLE) -> io::Result<OwnedHandle> {
    let mut copy: HANDLE = std::ptr::null_mut();
    // SAFETY: the current process's pseudo handle, and an out pointer.
    let process = unsafe { GetCurrentProcess() };
    check(unsafe { DuplicateHandle(process, handle, process, &mut copy, 0, 0, DUPLICATE_SAME_ACCESS) })?;
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(copy as _) })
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
/// WSL passes on) and without other terminals', as a sorted CreateProcessW
/// block.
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
    // The pipe `tapust --save-layout` reaches this tapust through.
    match crate::control::path() {
        Some(pipe) => winargs::set_var(&mut vars, crate::control::ENV, pipe.as_os_str()),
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
    /// The child's output, which the reader thread reads a copy of.
    output: OwnedHandle,
    name: String,
    started: Instant,
    /// The thread that reads the output, while the pane runs.
    reader: Option<Reader>,
}

/// The pane's session as its next holder goes on with it: copies of the
/// pipes, of the session's three handles and of the program's process.
pub struct Master {
    pub input: OwnedHandle,
    pub output: OwnedHandle,
    pub signal: OwnedHandle,
    pub reference: OwnedHandle,
    pub conhost: OwnedHandle,
    pub process: OwnedHandle,
}

impl Master {
    /// Its handles, in the order of `from_handles`.
    pub fn handles(&self) -> [&OwnedHandle; 6] {
        [&self.input, &self.output, &self.signal, &self.reference, &self.conhost, &self.process]
    }

    pub fn from_handles([input, output, signal, reference, conhost, process]: [OwnedHandle; 6]) -> Master {
        Master { input, output, signal, reference, conhost, process }
    }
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
        let console = Arc::new(Console(Mutex::new(Some(Session { hpc, adopted: false, owned: true }))));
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
        let name = winargs::program_name(line);
        Ok(Pty { console, process: child, input, output, name, started, reader: None })
    }

    /// The session another holder handed over, which this process goes on
    /// with. Until `hold`, dropping it leaves the session to that holder.
    pub fn adopt(master: Master) -> io::Result<Pty> {
        let Master { input, output, signal, reference, conhost, process } = master;
        // SAFETY: an allocation from the process heap, as kernel32 makes an HPCON.
        let block = unsafe { HeapAlloc(GetProcessHeap(), 0, size_of::<[HANDLE; 3]>()) }.cast::<[HANDLE; 3]>();
        if block.is_null() {
            return Err(io::Error::other("no memory for the pseudoconsole"));
        }
        let handles = [signal.into_raw_handle(), reference.into_raw_handle(), conhost.into_raw_handle()];
        // SAFETY: a block of the size of the three handles, which it owns from here.
        unsafe { block.write(handles.map(|handle| handle as HANDLE)) };
        let session = Session { hpc: block as HPCON, adopted: true, owned: false };
        let name = image_name(&process).unwrap_or_default();
        let console = Arc::new(Console(Mutex::new(Some(session))));
        Ok(Pty { console, process, input, output, name, started: Instant::now(), reader: None })
    }

    /// Ends the session when dropped, as a pseudoconsole tapust made does:
    /// one adopted does once the handoff is done.
    pub fn hold(&mut self) {
        self.console.hold();
    }

    /// The process on the other side, the same whichever holder has the session.
    pub fn pid(&self) -> u32 {
        // SAFETY: the process's handle.
        unsafe { GetProcessId(raw(&self.process)) }
    }

    /// Copies of what the next holder needs to go on with the session.
    fn master_copies(&self) -> io::Result<Master> {
        let [signal, reference, conhost] = self.console.copies()?;
        let (input, output, process) = (self.input.try_clone()?, self.output.try_clone()?, self.process.try_clone()?);
        Ok(Master { input, output, signal, reference, conhost, process })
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
        if self.console.owned() {
            // Closing the pseudoconsole ends the programs attached to it; the
            // reader reads the output to its end meanwhile.
            self.console.close();
        } else {
            // The session's other holder goes on with it, and with its output.
            if let Some(reader) = self.reader.take() {
                reader.stop();
            }
            self.console.forget();
        }
    }
}

/// The program's image name, without its directory and `.exe`.
fn image_name(process: &OwnedHandle) -> Option<String> {
    let mut name = [0u16; 1024];
    let mut len = name.len() as u32;
    // SAFETY: the process's handle, a buffer of `len` units and its length.
    check(unsafe { QueryFullProcessImageNameW(raw(process), PROCESS_NAME_WIN32, name.as_mut_ptr(), &mut len) }).ok()?;
    let path = String::from_utf16_lossy(&name[..len as usize]);
    Some(winargs::program_name(&format!("\"{path}\"")))
}

/// The reader thread, and what tells it to stop for another holder.
struct Reader {
    thread: JoinHandle<()>,
    halt: Arc<AtomicBool>,
}

impl Reader {
    /// Stops the thread once what it read is fed: a read it waits in is
    /// cancelled, which leaves the output in the pipe for the next reader.
    fn stop(self) {
        self.halt.store(true, Ordering::Release);
        while !self.thread.is_finished() {
            // SAFETY: the reader's thread, which this waits for.
            unsafe { CancelSynchronousIo(self.thread.as_raw_handle() as HANDLE) };
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = self.thread.join();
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
    pub fn start(pty: Pty, term: T, notify: impl Fn() + Send + 'static) -> io::Result<PaneIo<T>> {
        let shared = Arc::new(Shared {
            term: parking_lot::Mutex::new(term),
            dirty: AtomicBool::new(false),
            news: AtomicBool::new(false),
            want_lock: AtomicBool::new(false),
            exited: OnceLock::new(),
            pending: parking_lot::Mutex::new(std::collections::VecDeque::new()),
            port: Port { wake: event(false)? },
        });
        let mut io = PaneIo { pty, shared, thread: None, stop: Arc::new(AtomicBool::new(false)) };
        io.resume(notify)?;
        Ok(io)
    }

    /// Starts the reader and I/O threads again after `pause`.
    pub fn resume(&mut self, notify: impl Fn() + Send + 'static) -> io::Result<()> {
        if self.thread.is_some() {
            return Ok(());
        }
        let signals = Arc::new(Signals { fed: event(false)?, drained: event(true)? });
        let (input, process) = (self.pty.input.try_clone()?, self.pty.process.try_clone()?);
        let output = self.pty.output.try_clone()?;
        let halt = Arc::new(AtomicBool::new(false));
        let thread = {
            let (shared, signals, halt) = (self.shared.clone(), signals.clone(), halt.clone());
            // Unless stopped for another holder, the reader ends when the pipe
            // does: when the pseudoconsole closes.
            std::thread::Builder::new().name("pane-read".into()).spawn(move || read_loop(&shared, &output, &signals, &halt))?
        };
        let reader = Reader { thread, halt };
        self.stop.store(false, Ordering::Release);
        let (shared, stop, console, started) =
            (self.shared.clone(), self.stop.clone(), self.pty.console.clone(), self.pty.started);
        let io = std::thread::Builder::new().name("pane-io".into()).spawn(move || {
            io_loop(&shared, &stop, &input, &process, &console, &signals, started, notify)
        });
        match io {
            Ok(io) => {
                self.thread = Some(io);
                self.pty.reader = Some(reader);
                Ok(())
            }
            Err(err) => {
                reader.stop();
                Err(err)
            }
        }
    }
}

/// Handing the session over to another holder.
impl<T: Feed> PaneIo<T> {
    /// Stops the threads once the output read is in the terminal: the pipe
    /// keeps the rest for whoever reads it next.
    pub fn pause(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.shared.port.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Some(reader) = self.pty.reader.take() {
            reader.stop();
        }
    }

    /// Lets the session go without ending its program, once another holder
    /// has copies of its handles.
    pub fn release(mut self) {
        self.pause();
        self.pty.console.forget();
    }
}

/// What the next holder of a pane needs to go on with it.
pub struct Handoff {
    /// Copies of the session's handles.
    pub master: Master,
    /// The size of the terminal, which its state is for.
    pub cols: u16,
    pub rows: u16,
    /// The input not written to the session yet.
    pub pending: Vec<u8>,
    /// The terminal's state, as `Terminal::replay` writes it.
    pub replay: Vec<u8>,
}

impl<T: Feed + Borrow<term::Terminal>> PaneIo<T> {
    /// Stops the I/O for another holder, with what that needs to go on:
    /// `release` lets the pane go once it took them, `resume` goes on.
    pub fn hand_over(&mut self) -> io::Result<Handoff> {
        let master = self.pty.master_copies()?;
        self.pause();
        let guard = self.shared.term.lock();
        let term: &term::Terminal = (*guard).borrow();
        let (cols, rows, replay) = (term.cols(), term.rows(), term.replay());
        drop(guard);
        Ok(Handoff { master, cols, rows, pending: self.shared.pending_input(), replay })
    }
}

impl<T> Shared<T> {
    /// The input not written to the session yet, for the next holder to write.
    pub fn pending_input(&self) -> Vec<u8> {
        self.pending.lock().iter().copied().collect()
    }
}

fn read_loop<T: Feed>(shared: &Shared<T>, output: &OwnedHandle, signals: &Signals, halt: &AtomicBool) {
    let mut buf = vec![0u8; READ_BUFFER];
    while !halt.load(Ordering::Acquire) {
        let mut n = 0u32;
        // SAFETY: a buffer of its length and an out pointer; no overlapped I/O.
        let ok = unsafe { ReadFile(raw(output), buf.as_mut_ptr(), buf.len() as u32, &mut n, std::ptr::null_mut()) };
        if ok == 0 || n == 0 {
            if halt.load(Ordering::Acquire) {
                // Cancelled for another holder: the output is theirs.
                return;
            }
            // The pipe broke: the pseudoconsole closed, after flushing its output.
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

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

    use super::*;

    /// A pane of cmd.exe, which answers `set /a` with the number.
    fn cmd() -> PaneIo<term::Terminal> {
        let pty = Pty::spawn_line("cmd.exe /q /d /k", 80, 24, Path::new(r"C:\")).expect("cmd.exe");
        PaneIo::start(pty, term::Terminal::new(80, 24, 1000), || {}).expect("the pane's I/O")
    }

    fn shows(shared: &Shared<term::Terminal>, text: &str) -> bool {
        shared.term.lock().replay().windows(text.len()).any(|window| window == text.as_bytes())
    }

    fn wait_for(shared: &Shared<term::Terminal>, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !shows(shared, text) {
            assert!(Instant::now() < deadline, "{text:?} did not come in 10 s");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The process `pid`, to wait for.
    fn process(pid: u32) -> OwnedHandle {
        // SAFETY: a process id, opened only to wait for.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(!handle.is_null(), "the program runs");
        // SAFETY: a new handle that nothing else owns.
        unsafe { OwnedHandle::from_raw_handle(handle as _) }
    }

    fn ended(process: &OwnedHandle, wait: u32) -> bool {
        // SAFETY: a process handle to wait on.
        unsafe { WaitForSingleObject(raw(process), wait) == WAIT_OBJECT_0 }
    }

    /// A pane goes on with another holder, with its screen, and the same
    /// program answers there; the first holder lets it go without ending
    /// it, and the program ends with the holder that took it.
    #[test]
    fn a_pane_goes_on_with_another_holder() {
        let mut io = cmd();
        io.shared.write(b"set /a 6*7\r");
        wait_for(&io.shared, "42");
        let pid = io.pty.pid();
        let program = process(pid);
        let handoff = io.hand_over().expect("the pane handed over");
        let mut pty = Pty::adopt(handoff.master).expect("the session adopted");
        assert_eq!(pty.pid(), pid);
        io.release();
        assert!(!ended(&program, 500), "the program ended with the holder that let it go");
        let mut terminal = term::Terminal::new(handoff.cols, handoff.rows, 1000);
        terminal.feed(&handoff.replay);
        pty.hold();
        let io = PaneIo::start(pty, terminal, || {}).expect("the pane's I/O");
        assert!(shows(&io.shared, "42"), "the screen came along");
        io.shared.write(&handoff.pending);
        io.shared.write(b"set /a 6*9\r");
        wait_for(&io.shared, "54");
        drop(io);
        assert!(ended(&program, 10_000), "the program went on without its holder");
    }

    /// A pane whose taker goes before it holds the session goes on with
    /// its holder, which gets all of the program's output again.
    #[test]
    fn a_pane_not_taken_goes_on() {
        let mut io = cmd();
        io.shared.write(b"set /a 5*9\r");
        wait_for(&io.shared, "45");
        let handoff = io.hand_over().expect("the pane handed over");
        let taker = Pty::adopt(handoff.master).expect("the session adopted");
        drop(PaneIo::start(taker, term::Terminal::new(80, 24, 1000), || {}).expect("the taker's I/O"));
        io.resume(|| {}).expect("the pane goes on");
        io.shared.write(b"set /a 7*11\r");
        wait_for(&io.shared, "77");
    }
}
