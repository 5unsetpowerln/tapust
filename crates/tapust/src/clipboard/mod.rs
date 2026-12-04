//! The clipboard and the primary selection: Wayland's on Linux, Win32's
//! clipboard and a selection of tapust's own on Windows.

#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
pub use wayland::{close, init, load, store};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{close, init, load, store};

/// Which selection: the clipboard, or the primary selection that selecting
/// text sets and the middle button pastes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    Clipboard,
    Primary,
}
