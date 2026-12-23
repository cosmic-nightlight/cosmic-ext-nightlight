// SPDX-License-Identifier: MPL-2.0

//! The lock that keeps two of our processes from applying at once.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::sync::{Mutex, MutexGuard};

use super::record::runtime_file;

/// Runs `f` while holding a lock shared by all our processes.
///
/// The kernel drops the lock if we crash. With no runtime directory to keep it
/// in, `f` runs without one.
pub(super) fn with_apply_lock<T>(f: impl FnOnce() -> T) -> T {
    let Some(lock) = lock_file() else {
        return f();
    };
    // SAFETY: `lock` keeps the descriptor open for the whole call, and `flock`
    // only looks at the descriptor. Dropping `lock` releases it.
    unsafe {
        libc::flock(lock.as_raw_fd(), libc::LOCK_EX);
    }
    f()
}

/// Whether another process is applying right now, perhaps behind a password
/// prompt. Doesn't wait, so it is safe to call from a window.
pub(super) fn apply_in_flight() -> bool {
    let Some(lock) = lock_file() else {
        return false;
    };
    // SAFETY: `lock` keeps the descriptor open for the whole call, and `flock`
    // only looks at the descriptor. Dropping `lock` releases it.
    let taken = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    !taken
}

/// The file the lock is taken on.
///
/// Files in `$XDG_RUNTIME_DIR` keep their names from before 0.7.0. Old processes
/// keep running after an upgrade and have to share them.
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
