//! ghostty's bell-features = attention: the window asks the desktop to mark
//! it as needing attention, until it is active again.

#[cfg(target_os = "linux")]
mod wayland;

#[cfg(target_os = "linux")]
pub use wayland::Attention;

#[cfg(not(target_os = "linux"))]
pub use none::Attention;

/// Elsewhere the window is not marked.
#[cfg(not(target_os = "linux"))]
mod none {
    use std::rc::Rc;

    use gtk::gdk;
    use gtk::prelude::IsA;

    pub struct Attention;

    impl Attention {
        pub fn new(_display: &gdk::Display) -> Rc<Attention> {
            Rc::new(Attention)
        }

        pub fn request(&self, _window: &impl IsA<gtk::Native>) {}

        pub fn cancel(&self, _window: &impl IsA<gtk::Native>) {}
    }
}
