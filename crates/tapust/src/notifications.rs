//! ghostty's desktop_notifications.zig: sends and withdraws the desktop
//! notifications of one surface.

use std::cell::RefCell;
#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::hash::Hasher;
use std::rc::Rc;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::mainloop::{self, Source};
use crate::theme;

/// Notifications kept per surface: the server's dismissals are not tracked.
const LIMIT: usize = 64;
/// Notifications sent while the surface is focused expire after this.
const FOCUSED_TIMEOUT: Duration = Duration::from_secs(3);

struct Entry {
    hash: u64,
    timeout: Option<Source>,
}

pub struct DesktopNotifications {
    surface_id: u64,
    entries: RefCell<Vec<Entry>>,
}

/// What the notifier thread does: D-Bus calls wait for the notification
/// server, which the main thread must not. Windows' toasts have no key.
#[cfg_attr(windows, allow(dead_code))]
enum Request {
    Show { key: String, title: String, body: String, surface_id: u64 },
    Close { key: String },
}

/// Presents the surface with an id (ghostty's app.present-surface).
type Present = Box<dyn Fn(u64)>;

thread_local! {
    /// What a click on a notification does, on the main thread.
    static PRESENT: RefCell<Option<Present>> = const { RefCell::new(None) };
}

/// Sets what a click on a notification does with its surface's id.
pub fn on_present(present: impl Fn(u64) + 'static) {
    PRESENT.with_borrow_mut(|p| *p = Some(Box::new(present)));
}

fn notifier() -> &'static Mutex<Sender<Request>> {
    static NOTIFIER: OnceLock<Mutex<Sender<Request>>> = OnceLock::new();
    NOTIFIER.get_or_init(|| {
        let (sender, receiver) = channel::<Request>();
        let run = move || {
            #[cfg(target_os = "linux")]
            let mut shown: HashMap<String, notify_rust::NotificationHandle> = HashMap::new();
            for request in receiver {
                match request {
                    #[cfg(target_os = "linux")]
                    Request::Show { key, title, body, surface_id } => {
                        let mut notification = notify_rust::Notification::new();
                        notification.appname("tapust").summary(&title).body(&body).icon(theme::ICON).action("default", "Show");
                        // The same content replaces its notification.
                        if let Some(old) = shown.get(&key) {
                            notification.id(old.id());
                        }
                        match notification.show() {
                            Ok(handle) => {
                                wait_for_click(handle.id(), surface_id);
                                shown.insert(key, handle);
                            }
                            Err(err) => eprintln!("tapust: cannot show a notification: {err}"),
                        }
                    }
                    // A toast under tapust's AppUserModelID, which the
                    // installer registers.
                    #[cfg(windows)]
                    Request::Show { title, body, surface_id, .. } => {
                        let mut notification = notify_rust::Notification::new();
                        notification.appname("tapust").summary(&title).body(&body).app_id(theme::APP_ID);
                        match notification.show() {
                            Ok(handle) => wait_for_click(handle, surface_id),
                            Err(err) => eprintln!("tapust: cannot show a notification: {err}"),
                        }
                    }
                    #[cfg(target_os = "linux")]
                    Request::Close { key } => {
                        if let Some(handle) = shown.remove(&key) {
                            handle.close();
                        }
                    }
                    // Windows keeps a toast in the notification center until
                    // the user clears it: an application cannot withdraw it.
                    #[cfg(windows)]
                    Request::Close { .. } => {}
                }
            }
        };
        if let Err(err) = std::thread::Builder::new().name("notifier".into()).spawn(run) {
            eprintln!("tapust: cannot start the notifier: {err}");
        }
        Mutex::new(sender)
    })
}

/// A click on the notification `id` presents its surface; the thread ends
/// with the notification.
#[cfg(target_os = "linux")]
fn wait_for_click(id: u32, surface_id: u64) {
    let wait = move || {
        let _ = notify_rust::handle_action(id, |response| {
            if matches!(response, notify_rust::ActionResponse::Custom("default")) {
                present(surface_id);
            }
        });
    };
    let _ = std::thread::Builder::new().name("notification".into()).spawn(wait);
}

/// A click on the toast presents its surface; the thread ends with the toast.
#[cfg(windows)]
fn wait_for_click(toast: notify_rust::NotificationHandle, surface_id: u64) {
    let wait = move || {
        let _ = toast.wait_for_response(|response: &notify_rust::NotificationResponse| {
            if matches!(response, notify_rust::NotificationResponse::Default) {
                present(surface_id);
            }
        });
    };
    let _ = std::thread::Builder::new().name("notification".into()).spawn(wait);
}

/// Presents the surface `surface_id` on the main thread.
fn present(surface_id: u64) {
    mainloop::call(move || PRESENT.with_borrow(|p| p.as_ref().map(|p| p(surface_id))).unwrap_or(()));
}

fn request(request: Request) {
    let _ = notifier().lock().unwrap_or_else(|e| e.into_inner()).send(request);
}

/// ghostty's notificationHash: title and body as one byte string (ghostty
/// uses Wyhash; any hash keeps the same identities).
pub fn hash(title: &str, body: &str) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    hasher.write(title.as_bytes());
    hasher.write(body.as_bytes());
    hasher.finish()
}

/// ghostty's formatId: the same content from another surface stays separate.
fn id(surface_id: u64, hash: u64) -> String {
    format!("tapust-surface-{surface_id:x}-{hash:x}")
}

impl DesktopNotifications {
    pub fn new(surface_id: u64) -> Rc<DesktopNotifications> {
        Rc::new(DesktopNotifications { surface_id, entries: RefCell::new(Vec::new()) })
    }

    /// Sends a notification, replacing one with the same title and body.
    pub fn send(self: &Rc<Self>, focused: bool, title: &str, body: &str) {
        let hash = hash(title, body);
        if let Some(evicted) = self.track(hash) {
            self.clear_removed(evicted);
        }
        let title = if title.is_empty() { "tapust" } else { title }.to_owned();
        request(Request::Show { key: id(self.surface_id, hash), title, body: body.to_owned(), surface_id: self.surface_id });
        if focused {
            self.schedule_timeout(hash);
        }
    }

    /// Withdraws every notification and cancels their timers.
    pub fn clear(&self) {
        let entries = self.entries.take();
        for entry in entries {
            self.clear_removed(entry);
        }
    }

    /// Adds `hash` as the newest entry; returns the oldest when it no
    /// longer fits.
    fn track(&self, hash: u64) -> Option<Entry> {
        if let Some(removed) = self.remove(hash) {
            if let Some(timeout) = removed.timeout {
                timeout.remove();
            }
            self.entries.borrow_mut().push(Entry { hash, timeout: None });
            return None;
        }
        let mut entries = self.entries.borrow_mut();
        let evicted = (entries.len() >= LIMIT).then(|| entries.remove(0));
        entries.push(Entry { hash, timeout: None });
        evicted
    }

    /// Takes the entry out without keeping the others' order.
    fn remove(&self, hash: u64) -> Option<Entry> {
        let mut entries = self.entries.borrow_mut();
        let i = entries.iter().position(|e| e.hash == hash)?;
        Some(entries.swap_remove(i))
    }

    fn clear_removed(&self, removed: Entry) {
        if let Some(timeout) = removed.timeout {
            timeout.remove();
        }
        self.withdraw(removed.hash);
    }

    fn withdraw(&self, hash: u64) {
        request(Request::Close { key: id(self.surface_id, hash) });
    }

    fn schedule_timeout(self: &Rc<Self>, hash: u64) {
        let weak = Rc::downgrade(self);
        let source = mainloop::timeout_once(FOCUSED_TIMEOUT, move || {
            let Some(n) = weak.upgrade() else { return };
            // This source is the entry's timeout and ends by itself.
            if let Some(removed) = n.remove(hash) {
                n.withdraw(removed.hash);
            }
        });
        if let Some(entry) = self.entries.borrow_mut().iter_mut().find(|e| e.hash == hash) {
            entry.timeout = Some(source);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_follow_title_and_body_bytes() {
        assert_eq!(hash("Title", "Body"), hash("Title", "Body"));
        assert_ne!(hash("Title", "Body"), hash("Other", "Body"));
        assert_ne!(hash("Title", "Body"), hash("Title", "Other"));
        // Title and body are hashed as concatenated bytes.
        assert_eq!(hash("ab", "c"), hash("a", "bc"));
        assert_ne!(id(1, 5), id(2, 5));
    }

    #[test]
    fn replacing_moves_to_the_end_and_the_oldest_is_evicted() {
        let n = DesktopNotifications::new(1);
        for h in 0..LIMIT as u64 {
            assert!(n.track(h).is_none());
        }
        assert!(n.track(0).is_none());
        let hashes = |n: &DesktopNotifications| n.entries.borrow().iter().map(|e| e.hash).collect::<Vec<_>>();
        // The last entry took the replaced one's place.
        assert_eq!(hashes(&n)[0], LIMIT as u64 - 1);
        assert_eq!(hashes(&n)[LIMIT - 1], 0);
        assert_eq!(n.track(100).map(|e| e.hash), Some(LIMIT as u64 - 1));
        assert_eq!(hashes(&n).len(), LIMIT);
        assert!(n.remove(100).is_some() && n.remove(100).is_none());
    }
}
