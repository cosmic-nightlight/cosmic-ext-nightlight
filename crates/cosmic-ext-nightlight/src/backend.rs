// SPDX-License-Identifier: MPL-2.0

//! Changes the screen by running the privileged helper.
//!
//! [`apply`] is for changes the user asked for, and may show a password prompt.
//! [`reconcile`] is for everything else, like a sunset, and never does.
//!
//! See "Several processes, one screen" in docs/architecture.md, and
//! docs/flatpak-design.md for how this works from inside the sandbox.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

mod backoff;
mod defer;
mod displays;
mod helper;
mod host;
mod lock;
mod old_flatpak;
mod record;
mod setup;
mod worker;

use crate::config;

pub use defer::defer_without_setup;
pub use host::{in_flatpak, spawn_on_host_falling_back};
pub use old_flatpak::{retire_old_flatpak, setup_is_update};
pub use record::{distrust_older_record, TintState};
pub use setup::{host_setup, run_host_setup, HostSetup};
pub use worker::{
    apply_in_background, apply_in_background_reporting, preview_in_background,
    reconcile_in_background,
};

use backoff::{backing_off, clear_backoff, refused_since, settle_failure};
use displays::{displays_added, displays_settled, every_connected_display_asleep, NO_DISPLAYS};
use helper::{apply_unlocked, Failure};
use lock::with_apply_lock;
use record::{
    applied, discard_record_if_resumed, record_applied, record_modified, recorded_on_disk, Shown,
};
use setup::would_prompt;

/// Applies `state` for a user who asked for it, even if the record says it is
/// already showing. The record can be wrong, and toggling is the way out.
///
/// `requested_at` is when they asked. A prompt refused after that answers this
/// request too, so it isn't asked again.
fn apply_now(state: TintState, brightness: f32, requested_at: SystemTime) -> Outcome {
    with_apply_lock(|| {
        if outdated(state, brightness) {
            // Not a failure. The newer change's own apply reports how it went.
            println!("backend: skipping an apply the settings have moved on from");
            return Outcome::Overtaken;
        }
        if refused_since(requested_at) {
            println!("backend: skipping an apply the user already declined");
            return Outcome::Failed;
        }
        let wanted = Shown::now(state, brightness);
        if answered_since(recorded_on_disk(), record_modified(), &wanted, requested_at) {
            println!("backend: skipping an apply another process just made");
            return Outcome::Landed;
        }
        match apply_unlocked(state, brightness) {
            Ok(()) => {
                record_applied(&wanted);
                clear_backoff();
                Outcome::Landed
            }
            // On a partial apply some screens did change, so the toggle should stay.
            Err(failure) => {
                let settled = settle_failure(&wanted, failure);
                if settled || failure == Failure::Partial {
                    Outcome::Landed
                } else {
                    Outcome::Failed
                }
            }
        }
    })
}

/// What became of an [`apply_now`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// The screen shows it, or at least some of the displays do.
    Landed,
    /// The settings moved on before it ran, so it was never tried.
    Overtaken,
    /// It didn't take, most often because the password prompt was dismissed.
    Failed,
}

/// Whether the settings have moved on from `state` at `brightness`.
///
/// A request can wait a while for the lock. Without this, pressing the toggle
/// ten times would run ten applies. Callers must hold the apply lock.
fn outdated(state: TintState, brightness: f32) -> bool {
    let handler = config::handler();
    if handler.is_none() {
        return false;
    }
    let settings = config::Settings::load_from(&handler);
    let current = settings.tint_on().then_some(settings.temperature);
    superseded(current, settings.brightness as f32, state, brightness)
}

/// [`outdated`], given what the settings ask for now. Brightness only counts
/// while tinted, since turning off ignores it.
fn superseded(
    current: TintState,
    current_brightness: f32,
    state: TintState,
    brightness: f32,
) -> bool {
    current != state || (state.is_some() && current_brightness != brightness)
}

/// Whether another process has put `wanted` on the screen since the user asked.
///
/// With both windows open, the other one often applies a toggle first. A record
/// from before the request doesn't count, as it may be wrong.
fn answered_since(
    record: Option<Shown>,
    written: Option<SystemTime>,
    wanted: &Shown,
    requested_at: SystemTime,
) -> bool {
    record.as_ref() == Some(wanted) && written.is_some_and(|written| written >= requested_at)
}

/// Makes the displays show `state`, if they don't already.
///
/// Nobody asked for this change, so it never shows a password prompt. It returns
/// [`Reconcile::Pending`] instead.
pub fn reconcile(state: TintState, brightness: f32) -> Reconcile {
    with_apply_lock(|| {
        discard_record_if_resumed();
        // Inside the lock, since another process may just have applied this.
        let wanted = Shown::now(state, brightness);
        // Checked on every tick, so a change is timed from when it happened.
        let settled = displays_settled(&wanted.displays);
        let record = applied();
        if record.as_ref() == Some(&wanted) {
            return Reconcile::UpToDate;
        }
        // Whoever changed the settings has queued the newer state already.
        if outdated(state, brightness) {
            return Reconcile::UpToDate;
        }
        // Don't bounce the VT while every display is asleep. It wakes the panel, and
        // cosmic-idle doesn't notice, so the screen would stay lit until someone
        // touches the machine.
        if every_connected_display_asleep() {
            log_once(
                &DEFERRING_WHILE_ASLEEP,
                "deferring an unasked apply: every connected display is asleep",
            );
            // Record that they went dark, so that waking them counts as a change. A
            // display can come back without its tint.
            if let Some(record) = record.filter(|record| record.displays != NO_DISPLAYS) {
                record_applied(&Shown {
                    displays: NO_DISPLAYS.to_owned(),
                    ..record
                });
            }
            return Reconcile::Pending;
        }
        DEFERRING_WHILE_ASLEEP.store(false, Ordering::Relaxed);
        if backing_off(state) {
            return Reconcile::Pending;
        }
        // Checked last because it can cost several commands on the host.
        if would_prompt() {
            log_once(
                &DEFERRING_FOR_PASSWORD,
                "not applying unasked: it would ask for a password",
            );
            return Reconcile::Pending;
        }
        DEFERRING_FOR_PASSWORD.store(false, Ordering::Relaxed);
        // Set when only the lit displays differ from what we want.
        let same_tint = record.filter(|record| {
            record.state == wanted.state && record.brightness == wanted.brightness
        });
        if let Some(record) = &same_tint {
            // Never bounce the VT right after an unplug. It made cosmic-comp lose the
            // GPU on a hybrid laptop. The other displays keep their tint anyway.
            if !displays_added(&record.displays, &wanted.displays) {
                record_applied(&wanted);
                return Reconcile::UpToDate;
            }
            if !settled {
                return Reconcile::Pending;
            }
            println!("backend: a display lit up; re-applying the tint");
        }
        match apply_unlocked(state, brightness) {
            Ok(()) => {
                record_applied(&wanted);
                clear_backoff();
                Reconcile::Applied
            }
            // Don't retry. That is another VT bounce while the display may still be
            // coming up.
            Err(_) if same_tint.is_some() => {
                eprintln!("backend: re-applying for a new display failed; not retrying");
                record_applied(&wanted);
                clear_backoff();
                Reconcile::Applied
            }
            Err(failure) if settle_failure(&wanted, failure) => Reconcile::Applied,
            Err(_) => Reconcile::Pending,
        }
    })
}

/// Logs `message` unless `logged` is already set, and sets it.
fn log_once(logged: &AtomicBool, message: &str) {
    if !logged.swap(true, Ordering::Relaxed) {
        println!("backend: {message}");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reconcile {
    /// The displays already showed the wanted state.
    UpToDate,
    Applied,
    /// Not applied, but worth trying again later.
    Pending,
}

/// Set while holding off, so it is logged once and not on every tick.
static DEFERRING_WHILE_ASLEEP: AtomicBool = AtomicBool::new(false);

static DEFERRING_FOR_PASSWORD: AtomicBool = AtomicBool::new(false);

/// Applies a change from the command line and returns whether it landed.
pub fn apply(state: TintState, brightness: f32) -> bool {
    // Whatever overtook it applies its own change, so that counts as done.
    apply_now(state, brightness, SystemTime::now()) != Outcome::Failed
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::time::Duration;

    /// The other window applied the change after the click and recorded it.
    #[test]
    fn a_forced_apply_skips_a_state_applied_since_the_ask() {
        let asked = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let written = asked + Duration::from_millis(200);
        assert!(answered_since(
            Some(shown(Some(2600), 0.8)),
            Some(written),
            &shown(Some(2600), 0.8),
            asked
        ));
        assert!(answered_since(
            Some(shown(None, 1.0)),
            Some(written),
            &shown(None, 1.0),
            asked
        ));
    }

    pub(super) fn shown(state: TintState, brightness: f32) -> Shown {
        Shown::new(state, brightness, "card1-eDP-1".to_owned())
    }

    /// Another process recorded the same temperature, but the old brightness.
    #[test]
    fn a_forced_brightness_change_is_not_answered_by_the_old_brightness() {
        let asked = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let written = asked + Duration::from_millis(200);
        assert!(!answered_since(
            Some(shown(Some(2600), 0.8)),
            Some(written),
            &shown(Some(2600), 0.5),
            asked
        ));
    }

    /// A record from before the click may be wrong, so it doesn't count.
    #[test]
    fn a_forced_apply_still_runs_against_an_older_record() {
        let asked = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let written = asked - Duration::from_secs(60);
        assert!(!answered_since(
            Some(shown(Some(2600), 0.8)),
            Some(written),
            &shown(Some(2600), 0.8),
            asked
        ));
        assert!(!answered_since(
            Some(shown(Some(2600), 0.8)),
            None,
            &shown(Some(2600), 0.8),
            asked
        ));
    }

    #[test]
    fn a_forced_apply_runs_when_the_fresh_record_differs() {
        let asked = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let written = asked + Duration::from_millis(200);
        assert!(!answered_since(
            Some(shown(None, 1.0)),
            Some(written),
            &shown(Some(2600), 0.8),
            asked
        ));
        assert!(!answered_since(
            Some(shown(Some(3400), 0.8)),
            Some(written),
            &shown(Some(2600), 0.8),
            asked
        ));
        assert!(!answered_since(
            None,
            Some(written),
            &shown(Some(2600), 0.8),
            asked
        ));
    }

    /// Turning off ignores brightness, so a brightness change can't overtake it.
    #[test]
    fn only_a_tint_is_overtaken_by_a_brightness_change() {
        assert!(!superseded(None, 0.8, None, 1.0));
        assert!(superseded(Some(4000), 0.8, Some(4000), 1.0));
        assert!(!superseded(Some(4000), 0.8, Some(4000), 0.8));
        assert!(superseded(None, 1.0, Some(4000), 1.0));
        assert!(superseded(Some(4000), 1.0, None, 1.0));
    }

    /// A fixed "now", so the backoff tests don't depend on the clock.
    pub(super) fn t0() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_753_000_000)
    }
}
