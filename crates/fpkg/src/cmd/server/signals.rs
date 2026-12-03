//! Ctrl+C and SIGTERM while `fpkg server up`, `check` or `down` changes a stack. The first
//! signal is noted, and the command winds down at its next step: `check` and `down` remove
//! what they were removing, `up` starts nothing more. A line on standard error says what
//! fpkg finishes, once it notices the signal. Another signal at least a second later ends
//! the process at once, after a fixed line. One that comes sooner counts as the same:
//! `timeout` sends its signal to fpkg and then to its process group, and a Ctrl+C reaches
//! fpkg and the children in its group together.

use std::process::Child;
use std::sync::Mutex;
#[cfg(unix)]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
/// Whether the line that says what fpkg finishes has been printed.
static TOLD: AtomicBool = AtomicBool::new(false);
/// What fpkg finishes after a signal at the step under way.
static FINISHING: Mutex<String> = Mutex::new(String::new());
/// When the first signal came, in milliseconds of the monotonic clock (0: none yet).
#[cfg(unix)]
static FIRST: AtomicU64 = AtomicU64::new(0);

/// How long after the first signal another one ends the process.
#[cfg(unix)]
const AGAIN_AFTER_MS: u64 = 1000;

/// What the handler writes when another signal ends the process.
#[cfg(unix)]
const QUIT: &[u8] = b"\nfpkg: quit at once; a docker step of a removal that was under way runs on, nothing more is done, and fpkg server down, with the --stack you gave if you gave one, removes what is left of the stack\n";

/// Whether a signal has come since `catch`.
pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// The monotonic clock in milliseconds, never 0.
#[cfg(unix)]
fn now_ms() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime only writes the timespec it is given, and is async-signal-safe.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    let ms = u64::try_from(ts.tv_sec).unwrap_or(0) * 1000
        + u64::try_from(ts.tv_nsec).unwrap_or(0) / 1_000_000;
    ms.max(1)
}

#[cfg(unix)]
extern "C" fn on_signal(_: libc::c_int) {
    let now = now_ms();
    match FIRST.compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst) {
        Ok(_) => INTERRUPTED.store(true, Ordering::SeqCst),
        Err(first) if now.saturating_sub(first) >= AGAIN_AFTER_MS => {
            // SAFETY: write and _exit are async-signal-safe, and QUIT is a static byte
            // string.
            unsafe {
                libc::write(2, QUIT.as_ptr().cast(), QUIT.len());
                libc::_exit(130);
            }
        }
        Err(_) => {}
    }
}

/// Sets what fpkg finishes after a signal from this step on, for the line `notice` prints.
pub fn finishing(what: impl Into<String>) {
    if let Ok(mut f) = FINISHING.lock() {
        *f = what.into();
    }
}

/// Once a signal has come, says on standard error, once, what fpkg finishes before it
/// exits and that another Ctrl+C a second later quits at once.
pub fn notice() {
    if !interrupted() || TOLD.swap(true, Ordering::SeqCst) {
        return;
    }
    let what = FINISHING.lock().map(|f| f.clone()).unwrap_or_default();
    if what.is_empty() {
        eprintln!("interrupted: another Ctrl+C a second from now quits at once");
    } else {
        eprintln!("interrupted: {what}; another Ctrl+C a second from now quits at once");
    }
}

/// At the end of a command: once a signal has come and no line has said so yet, says
/// `what`, which tells that the signal came when nothing was left to finish.
pub fn closing(what: &str) {
    if interrupted() && !TOLD.swap(true, Ordering::SeqCst) {
        eprintln!("interrupted: {what}");
    }
}

/// From now on, SIGINT and SIGTERM set the flag instead of ending the process.
#[cfg(unix)]
pub fn catch() {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: the handler only touches atomics, reads the clock, writes a static byte
        // string and calls _exit, all async-signal-safe.
        unsafe {
            libc::signal(signal, on_signal as *const () as libc::sighandler_t);
        }
    }
}

/// Signals are not caught here: Ctrl+C ends the process as before.
#[cfg(not(unix))]
pub fn catch() {}

/// Asks a child to stop as Ctrl+C in a terminal would. A Ctrl+C typed in the terminal has
/// reached a child in fpkg's process group already; a SIGTERM sent to fpkg alone has not.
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
