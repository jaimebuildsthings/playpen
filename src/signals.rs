//! Signals that ask a run to end (Ctrl-C, kill, terminal closed).

use crate::error::{fail, Res};
use std::sync::atomic::{AtomicI32, Ordering};

/// The last signal asking this run to end.
static SIGNALLED: AtomicI32 = AtomicI32::new(0);

extern "C" fn note_signal(signal: libc::c_int) {
    SIGNALLED.store(signal, Ordering::SeqCst);
}

/// From now on, note these signals instead of dying from them.
pub(crate) fn watch() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only stores to an atomic, which is safe to do
        // inside a signal handler.
        unsafe { libc::signal(signal, note_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
}

/// Whether a signal has arrived.
pub(crate) fn received() -> bool {
    SIGNALLED.load(Ordering::SeqCst) != 0
}

/// Stop setting up once a signal has arrived; the caller's cleanup then runs.
pub(crate) fn check_interrupted() -> Res<()> {
    if received() {
        return Err(fail!("Interrupted."));
    }
    Ok(())
}
