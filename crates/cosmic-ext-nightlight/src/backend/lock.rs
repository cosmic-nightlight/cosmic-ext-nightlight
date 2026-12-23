// SPDX-License-Identifier: MPL-2.0

//! The lock that keeps two of our processes from applying at once.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::sync::{Mutex, MutexGuard};

use super::record::runtime_file;

/// Runs `f` holding an exclusive lock shared by every cosmic-ext-nightlight process.
///
/// The applet, the settings window, and the daemon can all notice the same
/// schedule boundary at once. Each apply bounces the VT to steal DRM master, so
/// two running at once would fight over it and show the user two flickers where
/// one would do. Whoever gets the lock second re-reads the record, finds the
/// state already applied, and does nothing.
///
/// The lock is advisory `flock`, released by the kernel when the file closes, so
/// a killed holder cannot wedge it. Without a runtime directory to keep it in we
/// simply run unserialized, which is what the app did before.
pub(super) fn with_apply_lock<T>(f: impl FnOnce() -> T) -> T {
    let Some(lock) = lock_file() else {
        return f();
    };
    // SAFETY: `lock` owns a live file descriptor for the whole call, and
    // `flock` only ever inspects the descriptor. The lock is released when
    // `lock` is dropped at the end of this function.
    unsafe {
        libc::flock(lock.as_raw_fd(), libc::LOCK_EX);
    }
    f()
}

/// Whether one of our processes is part-way through an apply right now.
///
/// A non-blocking probe of the same lock [`with_apply_lock`] takes: whoever is
/// applying holds it across the whole privileged call, so failing to take it
/// means a change is in flight — most likely with a password prompt up, waiting
/// on the user.
///
/// Only ever consulted in order to *decline* to act, because that is the only
/// honest reading of it: taking the lock says nothing was in flight a moment
/// ago, not that nothing will be a moment later. Nothing here waits, since the
/// callers are GUI event loops and the wait is as long as a person takes to type
/// a password. Without a runtime directory to lock in we answer "no", which is
/// the same way [`with_apply_lock`] fails open.
pub(super) fn apply_in_flight() -> bool {
    let Some(lock) = lock_file() else {
        return false;
    };
    // SAFETY: `lock` owns a live file descriptor for the whole call, and `flock`
    // only ever inspects the descriptor. A lock we do take is released when
    // `lock` is dropped at the end of this function.
    let taken = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    !taken
}

/// Opens (creating if needed) the file the apply lock is taken on. `None` when
/// there is no runtime directory, or it can't be written.
///
/// This and the other files we keep in `$XDG_RUNTIME_DIR` still carry the
/// package's name before 0.7.0, on purpose. Processes started before an upgrade
/// run on beside new ones until the session ends, and they only share the lock
/// and the record of what is on screen if the names match. The old packages'
/// removal scripts also clear `cosmic-nightlight-shown` by that name.
fn lock_file() -> Option<File> {
    File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(runtime_file("cosmic-nightlight-apply.lock")?)
        .ok()
}

/// Locks a mutex, even one whose last holder panicked.
pub(super) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}
