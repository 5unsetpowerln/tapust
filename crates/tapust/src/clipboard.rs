//! The Wayland clipboard and primary selection, through smithay-clipboard,
//! which serves them on a thread of its own with its own queue on the
//! display connection winit opened.

use std::cell::RefCell;
use std::ffi::c_void;

use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};

struct Clipboard(smithay_clipboard::Clipboard);

thread_local! {
    /// The display's clipboard, once the first window is open.
    static CLIPBOARD: RefCell<Option<Clipboard>> = const { RefCell::new(None) };
}

/// Which selection: the clipboard, or the primary selection that selecting
/// text sets and the middle button pastes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    Clipboard,
    Primary,
}

/// Opens the clipboard of the display `window` is on, unless it is open;
/// there is none away from Wayland.
pub fn init(window: &impl HasDisplayHandle) {
    if CLIPBOARD.with_borrow(Option::is_none) {
        let clipboard = Clipboard::new(window);
        CLIPBOARD.with_borrow_mut(|c| *c = clipboard);
    }
}

/// Closes the clipboard, before the display connection goes.
pub fn close() {
    CLIPBOARD.with_borrow_mut(Option::take);
}

/// Puts `text` on `selection`. `html` is the same text styled, which the
/// clipboard does not offer yet.
pub fn store(selection: Selection, text: &str, _html: Option<&str>) {
    CLIPBOARD.with_borrow(|c| {
        if let Some(c) = c {
            c.store(selection, text);
        }
    });
}

/// The text on `selection`, waiting for its owner to send it.
pub fn load(selection: Selection) -> Option<String> {
    CLIPBOARD.with_borrow(|c| c.as_ref()?.load(selection))
}

impl Clipboard {
    fn new(window: &impl HasDisplayHandle) -> Option<Clipboard> {
        let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else { return None };
        let display: *mut c_void = display.display.as_ptr();
        // SAFETY: winit's wl_display, which outlives the clipboard: the
        // application drops it before the event loop ends.
        Some(Clipboard(unsafe { smithay_clipboard::Clipboard::new(display) }))
    }

    fn store(&self, selection: Selection, text: &str) {
        match selection {
            Selection::Clipboard => self.0.store(text),
            Selection::Primary => self.0.store_primary(text),
        }
    }

    /// The selection's text, waiting for its owner to send it; none when
    /// it is empty or holds no text.
    fn load(&self, selection: Selection) -> Option<String> {
        match selection {
            Selection::Clipboard => self.0.load(),
            Selection::Primary => self.0.load_primary(),
        }
        .ok()
    }
}
