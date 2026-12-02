//! The main thread's work between winit's events, as glib's main context
//! gave it to the GTK version: timers, callbacks for when the events at
//! hand are handled (idle), and calls from other threads. winit's loop runs
//! `dispatch` before it waits, and waits until the next timer is due.

use std::cell::{Cell, RefCell};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use winit::event_loop::EventLoopProxy;

/// A call from another thread, which the main thread runs.
pub type Call = Box<dyn FnOnce() + Send>;

/// A timer, which `remove` cancels (glib's SourceId).
#[derive(Debug, PartialEq, Eq)]
pub struct Source(u64);

struct Timer {
    id: u64,
    due: Instant,
    /// Repeats this often while its callback returns true.
    every: Option<Duration>,
    run: Box<dyn FnMut() -> bool>,
}

#[derive(Default)]
struct Timers {
    next_id: u64,
    timers: Vec<Timer>,
    /// The timer running now, which it may remove itself.
    running: Option<u64>,
    running_removed: bool,
}

thread_local! {
    static TIMERS: RefCell<Timers> = RefCell::new(Timers::default());
    static IDLE: RefCell<Vec<Box<dyn FnOnce()>>> = const { RefCell::new(Vec::new()) };
    /// Something asked the loop to look again before it waits.
    static WOKEN: Cell<bool> = const { Cell::new(false) };
}

static PROXY: OnceLock<Mutex<EventLoopProxy<Call>>> = OnceLock::new();

/// Lets other threads reach the main thread through winit's loop.
pub fn set_proxy(proxy: EventLoopProxy<Call>) {
    let _ = PROXY.set(Mutex::new(proxy));
}

/// Runs `f` on the main thread, from any thread; nothing happens once the
/// loop is gone.
pub fn call(f: impl FnOnce() + Send + 'static) {
    if let Some(proxy) = PROXY.get() {
        let _ = proxy.lock().unwrap_or_else(|e| e.into_inner()).send_event(Box::new(f));
    }
}

fn add(after: Duration, every: Option<Duration>, run: Box<dyn FnMut() -> bool>) -> Source {
    TIMERS.with_borrow_mut(|t| {
        t.next_id += 1;
        let id = t.next_id;
        t.timers.push(Timer { id, due: Instant::now() + after, every, run });
        Source(id)
    })
}

/// Runs `f` once after `after` (glib's timeout_add_local_once).
pub fn timeout_once(after: Duration, f: impl FnOnce() + 'static) -> Source {
    let mut f = Some(f);
    add(
        after,
        None,
        Box::new(move || {
            if let Some(f) = f.take() {
                f();
            }
            false
        }),
    )
}

/// Runs `f` every `every` while it returns true (glib's timeout_add_local).
pub fn timeout(every: Duration, f: impl FnMut() -> bool + 'static) -> Source {
    add(every, Some(every), Box::new(f))
}

/// Runs `f` once the events at hand are handled (glib's idle_add_local_once).
pub fn idle_once(f: impl FnOnce() + 'static) {
    IDLE.with_borrow_mut(|idle| idle.push(Box::new(f)));
    WOKEN.set(true);
}

impl Source {
    /// Cancels the timer; one that already ran once and ended is gone anyway.
    pub fn remove(self) {
        TIMERS.with_borrow_mut(|t| {
            if t.running == Some(self.0) {
                t.running_removed = true;
            }
            t.timers.retain(|timer| timer.id != self.0);
        });
    }
}

fn run_idle() -> bool {
    let mut ran = false;
    // Callbacks may add more; a bounded number of rounds keeps a callback
    // that keeps adding itself from holding the loop.
    for _ in 0..64 {
        let batch = IDLE.with_borrow_mut(std::mem::take);
        if batch.is_empty() {
            break;
        }
        ran = true;
        for f in batch {
            f();
        }
    }
    ran
}

/// Runs the due timer that is due first; false when none is due.
fn run_due_timer(now: Instant) -> bool {
    let timer = TIMERS.with_borrow_mut(|t| {
        let i = t.timers.iter().enumerate().filter(|(_, timer)| timer.due <= now).min_by_key(|(_, timer)| timer.due)?.0;
        let timer = t.timers.swap_remove(i);
        t.running = Some(timer.id);
        t.running_removed = false;
        Some(timer)
    });
    let Some(mut timer) = timer else { return false };
    let again = (timer.run)();
    TIMERS.with_borrow_mut(|t| {
        t.running = None;
        if let (true, false, Some(every)) = (again, t.running_removed, timer.every) {
            timer.due = now.max(timer.due) + every;
            t.timers.push(timer);
        }
    });
    true
}

/// Runs the idle callbacks and the due timers; returns when the next timer
/// is due, or `Some(now)` when the loop should look again at once.
pub fn dispatch() -> Option<Instant> {
    WOKEN.set(false);
    run_idle();
    let now = Instant::now();
    while run_due_timer(now) {
        run_idle();
    }
    if WOKEN.get() {
        return Some(Instant::now());
    }
    TIMERS.with_borrow(|t| t.timers.iter().map(|timer| timer.due).min())
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    #[test]
    fn timers_run_in_order_repeat_and_go_when_removed() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let l = log.clone();
        timeout_once(Duration::ZERO, move || l.borrow_mut().push("once"));
        let (l, count) = (log.clone(), Rc::new(Cell::new(0)));
        let c = count.clone();
        timeout(Duration::ZERO, move || {
            c.set(c.get() + 1);
            l.borrow_mut().push("every");
            c.get() < 3
        });
        let l = log.clone();
        let gone = timeout_once(Duration::ZERO, move || l.borrow_mut().push("removed"));
        gone.remove();
        let l = log.clone();
        idle_once(move || l.borrow_mut().push("idle"));
        let deadline = Instant::now() + Duration::from_secs(1);
        while count.get() < 3 && Instant::now() < deadline {
            dispatch();
        }
        let log = log.borrow();
        assert_eq!(log[0], "idle");
        assert_eq!(log.iter().filter(|e| **e == "every").count(), 3);
        assert_eq!(log.iter().filter(|e| **e == "once").count(), 1);
        assert!(!log.contains(&"removed"));
        assert_eq!(dispatch(), None);
    }

    #[test]
    fn a_timer_removes_itself_while_it_runs() {
        let source = Rc::new(RefCell::new(None::<Source>));
        let (s, runs) = (source.clone(), Rc::new(Cell::new(0)));
        let r = runs.clone();
        *source.borrow_mut() = Some(timeout(Duration::ZERO, move || {
            r.set(r.get() + 1);
            if let Some(source) = s.borrow_mut().take() {
                source.remove();
            }
            true
        }));
        dispatch();
        dispatch();
        assert_eq!(runs.get(), 1);
    }
}
