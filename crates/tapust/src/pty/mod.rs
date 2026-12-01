//! Pseudo-terminals, the shell process and each pane's I/O thread.
//!
//! The I/O thread reads PTY output in large chunks and parses it under the
//! terminal lock. While the renderer holds the lock, the I/O thread keeps
//! reading into its buffer instead of waiting, so one lock acquisition parses
//! as much as possible. The renderer can ask for the lock with
//! [`Shared::want_lock`]; the I/O thread then releases it after the chunk it
//! is parsing. It also watches the child process, as ghostty does, and
//! reports its exit once the output read so far is parsed.
//!
//! The PTY and the I/O thread are the platform's (`unix`, `windows`); this module holds
//! what the rest of tapust sees of them.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use parking_lot::Mutex;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as sys;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;
#[cfg(any(windows, test))]
mod winargs;

pub use sys::Pty;

const READ_BUFFER: usize = 1 << 20;

/// What the I/O thread drives: a terminal, or a recorder in tests.
pub trait Feed: Send + 'static {
    fn feed(&mut self, bytes: &[u8]);
    /// Bytes to send back to the application (query replies).
    fn take_replies(&mut self) -> Option<Vec<u8>>;
    /// Whether the application must hear of a change besides the cells.
    fn take_news(&mut self) -> bool;
}

impl Feed for term::Terminal {
    fn feed(&mut self, bytes: &[u8]) {
        term::Terminal::feed(self, bytes);
    }

    fn take_replies(&mut self) -> Option<Vec<u8>> {
        term::Terminal::take_replies(self)
    }

    fn take_news(&mut self) -> bool {
        term::Terminal::take_news(self)
    }
}

/// The variables tapust set for GTK, with the values it found, which
/// programs started in the panes get back.
static FOUND: Mutex<Vec<(&'static str, Option<OsString>)>> = Mutex::new(Vec::new());

/// Sets a variable GTK reads as it starts. Must run before GTK starts and
/// before any thread does.
pub fn set_for_gtk(name: &'static str, value: impl AsRef<std::ffi::OsStr>) {
    let found = std::env::var_os(name);
    // SAFETY: no other thread runs yet, so none reads the environment.
    unsafe { std::env::set_var(name, value) };
    FOUND.lock().push((name, found));
}

/// The variables tapust set for GTK, each with the value a program started
/// in a pane gets: the one tapust found, or none.
fn found_for_gtk() -> Vec<(&'static str, Option<OsString>)> {
    FOUND.lock().clone()
}

/// Keeps GTK from setting up Vulkan, as ghostty does: the window is then
/// drawn with GL like the panes, without Vulkan's start-up time or a copy
/// of each pane's GL texture into Vulkan. Must run before GTK starts and
/// before any thread does.
pub fn disable_vulkan() {
    let mut value = std::env::var_os("GDK_DISABLE").filter(|v| !v.is_empty()).unwrap_or_default();
    if !value.is_empty() {
        value.push(",");
    }
    value.push("vulkan");
    set_for_gtk("GDK_DISABLE", value);
}

/// Variables that identify another terminal or multiplexer to its programs.
const OTHER_TERMINALS: [&str; 19] = [
    "TMUX",
    "TMUX_PANE",
    "STY",
    "VTE_VERSION",
    "KITTY_WINDOW_ID",
    "KITTY_PID",
    "KITTY_PUBLIC_KEY",
    "WEZTERM_PANE",
    "WEZTERM_UNIX_SOCKET",
    "WEZTERM_EXECUTABLE",
    "GHOSTTY_RESOURCES_DIR",
    "GHOSTTY_BIN_DIR",
    "GHOSTTY_SHELL_FEATURES",
    "ALACRITTY_SOCKET",
    "ALACRITTY_WINDOW_ID",
    "KONSOLE_VERSION",
    "LC_TERMINAL",
    "LC_TERMINAL_VERSION",
    "WINDOWID",
];

/// How the child process ended (ghostty's Message.ChildExited).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildExit {
    /// The exit status, or the number of the signal that killed it.
    pub code: u32,
    /// From the spawn to the exit.
    pub runtime: Duration,
}

/// What a pane runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Program {
    /// The login shell as a login shell (argv[0] prefixed with '-', like tmux).
    LoginShell,
    /// A program and its arguments.
    Argv(Vec<OsString>),
    /// ghostty's shell command: a command line for `/bin/sh -c`.
    ShellCommand(String),
}

/// tmux 3.6 `parse_window_name`.
#[cfg(any(unix, test))]
pub fn parse_window_name(input: &str) -> String {
    let mut name = input.strip_prefix('"').unwrap_or(input);
    name = &name[..name.find('"').unwrap_or(name.len())];
    name = name.strip_prefix("exec ").unwrap_or(name);
    name = name.trim_start_matches([' ', '-']);
    name = &name[..name.find(' ').unwrap_or(name.len())];
    while let Some(last) = name.chars().last().filter(|_| name.len() > 1) {
        if last.is_ascii_alphanumeric() || last.is_ascii_punctuation() {
            break;
        }
        name = &name[..name.len() - last.len_utf8()];
    }
    if name.starts_with('/') {
        name = std::path::Path::new(name).file_name().and_then(|n| n.to_str()).unwrap_or(name);
    }
    name.to_owned()
}

/// State shared between a pane's I/O thread and the main thread.
pub struct Shared<T> {
    pub term: Mutex<T>,
    /// Set by the I/O thread after it changed the terminal; cleared by the renderer.
    pub dirty: AtomicBool,
    /// Set by the I/O thread when the terminal has news besides the cells
    /// (Feed::take_news); cleared by the application when woken for it.
    pub news: AtomicBool,
    /// Set by the renderer while it waits for the terminal lock.
    pub want_lock: AtomicBool,
    pub exited: OnceLock<ChildExit>,
    pending: Mutex<VecDeque<u8>>,
    port: sys::Port,
}

impl<T> Shared<T> {
    /// ghostty's password input heuristic: the program reads a line
    /// without echoing it.
    pub fn password_input(&self) -> bool {
        self.port.password_input()
    }

    /// Writes input for the application: directly when the PTY takes it,
    /// otherwise the rest is queued for the I/O thread, keeping byte order.
    pub fn write(&self, bytes: &[u8]) {
        let mut pending = self.pending.lock();
        let mut rest = bytes;
        if pending.is_empty() {
            while !rest.is_empty() {
                let n = self.port.try_write(rest);
                if n == 0 {
                    break;
                }
                rest = &rest[n..];
            }
        }
        if !rest.is_empty() {
            pending.extend(rest);
            drop(pending);
            self.port.wake();
        }
    }
}

impl PaneIo<term::Terminal> {
    /// The directory a pane split from this one starts in: the one the
    /// shell reported last (OSC 7, as ghostty inherits), which follows the
    /// shell's `cd` whatever program it runs; else the foreground process's,
    /// as tmux's pane_current_path.
    pub fn cwd(&self) -> Option<PathBuf> {
        let reported = self.shared.term.lock().reported_cwd().map(PathBuf::from);
        reported.filter(|dir| dir.is_dir()).or_else(|| self.pty.foreground_cwd())
    }
}

/// A running pane: its PTY and I/O thread.
pub struct PaneIo<T> {
    pub pty: Pty,
    pub shared: Arc<Shared<T>>,
    thread: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

impl<T> Drop for PaneIo<T> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.shared.port.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_names_follow_tmux() {
        assert_eq!(parse_window_name("-bash"), "bash");
        assert_eq!(parse_window_name("/usr/bin/vim"), "vim");
        assert_eq!(parse_window_name("\"exec  /bin/zsh\" -l"), "zsh");
        assert_eq!(parse_window_name("python3 script.py"), "python3");
    }
}
