//! Win32's clipboard, with a copy as Unicode text and as the HTML Format,
//! owned by a message-only window of the main thread, whose messages
//! winit's loop dispatches. Windows has no primary selection: tapust keeps
//! one of its own, as ghostty does on macOS, so that selecting text and
//! pasting it with the middle button work within tapust.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, RegisterClassW, WNDCLASSW,
};
use winit::raw_window_handle::HasDisplayHandle;

use super::Selection;

thread_local! {
    /// The window that owns what tapust puts on the clipboard.
    static OWNER: Cell<HWND> = const { Cell::new(std::ptr::null_mut()) };
    /// tapust's own primary selection.
    static PRIMARY: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Makes the clipboard's owner window, unless there is one.
pub fn init(_window: &impl HasDisplayHandle) {
    if !OWNER.get().is_null() {
        return;
    }
    let class: Vec<u16> = "tapust-clipboard\0".encode_utf16().collect();
    // SAFETY: a class with the default window procedure, registered once,
    // and a message-only window of it on this thread.
    let window = unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
        CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        )
    };
    OWNER.set(window);
}

/// Destroys the owner window as tapust ends; Windows keeps what it put on
/// the clipboard.
pub fn close() {
    let window = OWNER.replace(std::ptr::null_mut());
    if !window.is_null() {
        // SAFETY: the window this thread made.
        unsafe { DestroyWindow(window) };
    }
}

/// Puts `text` on `selection`, with `html`, the same text styled, as the
/// HTML Format beside it.
pub fn store(to: Selection, text: &str, html: Option<&str>) {
    if to == Selection::Primary {
        PRIMARY.set(Some(text.to_owned()));
        return;
    }
    let Some(_open) = Open::new() else { return };
    // Windows' text has CRLF line endings.
    let text: Vec<u16> = crlf(text).encode_utf16().chain([0]).collect();
    // SAFETY: the clipboard is open, and each global is handed to it or
    // freed.
    unsafe {
        EmptyClipboard();
        set(u32::from(CF_UNICODETEXT), bytes_of(&text));
        if let Some(html) = html {
            let format: Vec<u16> = "HTML Format\0".encode_utf16().collect();
            let mut cf_html = cf_html(&crlf(html)).into_bytes();
            cf_html.push(0);
            set(RegisterClipboardFormatW(format.as_ptr()), &cf_html);
        }
    }
}

/// The text on `selection`, with LF line endings; none when it is empty or
/// holds no text.
pub fn load(from: Selection) -> Option<String> {
    if from == Selection::Primary {
        return PRIMARY.with_borrow(Clone::clone);
    }
    let _open = Open::new()?;
    // SAFETY: the clipboard is open; its data is read while locked.
    let text = unsafe {
        let data = GetClipboardData(u32::from(CF_UNICODETEXT));
        if data.is_null() {
            return None;
        }
        let units = GlobalSize(data) / 2;
        let locked = GlobalLock(data).cast::<u16>();
        if locked.is_null() {
            return None;
        }
        let all = std::slice::from_raw_parts(locked, units);
        let text = String::from_utf16_lossy(&all[..all.iter().position(|&u| u == 0).unwrap_or(units)]);
        GlobalUnlock(data);
        text
    };
    Some(text.replace("\r\n", "\n"))
}

/// The clipboard, open while this lives; another program may hold it a
/// moment.
struct Open;

impl Open {
    fn new() -> Option<Open> {
        for _ in 0..10 {
            // SAFETY: the owner window of this thread, or none.
            if unsafe { OpenClipboard(OWNER.get()) } != 0 {
                return Some(Open);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: the clipboard this opened.
        unsafe { CloseClipboard() };
    }
}

/// Hands `data` to the open clipboard as `format`.
///
/// # Safety
/// The clipboard must be open.
unsafe fn set(format: u32, data: &[u8]) {
    // SAFETY: a new movable global of the data's size, filled while locked;
    // the clipboard owns it once set, else it is freed.
    unsafe {
        let global: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, data.len());
        if global.is_null() {
            return;
        }
        let locked = GlobalLock(global).cast::<u8>();
        if locked.is_null() {
            GlobalFree(global);
            return;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), locked, data.len());
        GlobalUnlock(global);
        if SetClipboardData(format, global as HANDLE).is_null() {
            GlobalFree(global);
        }
    }
}

fn bytes_of(units: &[u16]) -> &[u8] {
    // SAFETY: u16s seen as their bytes, in the machine's order.
    unsafe { std::slice::from_raw_parts(units.as_ptr().cast(), units.len() * 2) }
}

/// `text` with each LF that has no CR before it as CRLF.
fn crlf(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cr = false;
    for c in text.chars() {
        if c == '\n' && !cr {
            out.push('\r');
        }
        out.push(c);
        cr = c == '\r';
    }
    out
}

/// The HTML Format: a header with the byte offsets of the document and of
/// the fragment, then a document around the fragment `html`.
fn cf_html(html: &str) -> String {
    const HEADER: &str = "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\n\
                          StartFragment:0000000000\r\nEndFragment:0000000000\r\n";
    let start_html = HEADER.len();
    let before = "<html><body>\r\n<!--StartFragment-->";
    let after = "<!--EndFragment-->\r\n</body></html>";
    let start_fragment = start_html + before.len();
    let end_fragment = start_fragment + html.len();
    let end_html = end_fragment + after.len();
    format!(
        "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\n\
         StartFragment:{start_fragment:010}\r\nEndFragment:{end_fragment:010}\r\n{before}{html}{after}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_gets_crlf_line_endings_once() {
        assert_eq!(crlf("a\nb\r\nc\n"), "a\r\nb\r\nc\r\n");
    }

    // The offsets point at the document and at the fragment in it.
    #[test]
    fn the_html_format_tells_where_the_fragment_is() {
        let doc = cf_html("<div>x</div>");
        let field = |name: &str| -> usize {
            let at = doc.find(name).unwrap() + name.len() + 1;
            doc[at..at + 10].parse().unwrap()
        };
        assert_eq!(&doc[field("StartFragment")..field("EndFragment")], "<div>x</div>");
        assert!(doc[field("StartHTML")..].starts_with("<html>"));
        assert_eq!(field("EndHTML"), doc.len());
    }
}
