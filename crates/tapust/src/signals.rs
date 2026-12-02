//! A request to stop from outside (SIGTERM, SIGHUP, SIGINT) ends the
//! sessions like an unconfirmed quit, so the panes hang up their programs.
//! The handler only writes to a pipe, which a thread reads and passes to the
//! main thread, as glib's unix_signal_add does.

use std::io::Read;
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicI32, Ordering};

use crate::mainloop;

/// The pipe's writing end, for the handler.
static WRITE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(_: libc::c_int) {
    let fd = WRITE.load(Ordering::Relaxed);
    // SAFETY: write is async-signal-safe; a full pipe already has a byte.
    unsafe { libc::write(fd, [1u8].as_ptr().cast(), 1) };
}

pub fn listen() -> std::io::Result<()> {
    let mut fds = [0; 2];
    // SAFETY: two descriptors for the pipe, closed on exec.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the pipe's new descriptors, owned from here on.
    let read = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    WRITE.store(fds[1], Ordering::Relaxed);
    for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        // SAFETY: a handler that only writes to the pipe.
        unsafe { libc::signal(signal, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
    let mut pipe = std::fs::File::from(read);
    std::thread::Builder::new().name("signals".into()).spawn(move || {
        let mut byte = [0u8];
        while pipe.read_exact(&mut byte).is_ok() {
            mainloop::call(crate::app::close_all);
        }
    })?;
    Ok(())
}
