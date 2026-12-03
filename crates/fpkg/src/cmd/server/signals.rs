//! Ctrl+C and SIGTERM during `fpkg server check`, which removes the stack it started
//! before it exits. The first signal is noted, and the command winds down at its next
//! step; a second one ends the process at once.

use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Whether a signal has come since `catch`.
pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

#[cfg(unix)]
extern "C" fn on_signal(_: libc::c_int) {
    if INTERRUPTED.swap(true, Ordering::SeqCst) {
        // SAFETY: _exit is async-signal-safe.
        unsafe { libc::_exit(130) };
    }
}

/// From now on, SIGINT and SIGTERM set the flag instead of ending the process.
#[cfg(unix)]
pub fn catch() {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: the handler only touches an atomic and calls _exit, both
        // async-signal-safe.
        unsafe {
            libc::signal(signal, on_signal as *const () as libc::sighandler_t);
        }
    }
}

/// Signals are not caught here: Ctrl+C ends the process as before.
#[cfg(not(unix))]
pub fn catch() {}

/// Asks a child to stop as Ctrl+C in a terminal would. A Ctrl+C typed in the terminal has
/// reached it already; a SIGTERM sent to fpkg alone has not.
#[cfg(unix)]
pub fn forward(child: &mut Child) {
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: kill only sends a signal to the process of the child, which has not
        // been waited for yet.
        unsafe {
            libc::kill(pid, libc::SIGINT);
        }
    }
}

#[cfg(not(unix))]
pub fn forward(child: &mut Child) {
    let _ = child.kill();
}
