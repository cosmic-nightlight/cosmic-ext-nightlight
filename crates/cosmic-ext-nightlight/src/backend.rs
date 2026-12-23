// SPDX-License-Identifier: MPL-2.0

//! Backend bridge from the (unprivileged) GUI/daemon to the privileged
//! `cosmic-ext-nightlight-helper`.
//!
//! Setting the DRM gamma under COSMIC requires root (to switch VTs and grab
//! the DRM master lock), so the GUI never touches DRM directly. Instead it
//! shells out to the helper through `pkexec`; the bundled polkit rule lets
//! members of the `wheel`/`sudo` group run it without a password prompt.
//!
//! Inside a flatpak the same call is prefixed with `flatpak-spawn --host`, so
//! pkexec and the helper both run on the host — the sandbox has no way to hold
//! DRM master itself, whatever permissions it is given. See [`in_flatpak`].
//! Which helper the host runs is then a question of what the user has set up:
//! a root-owned copy at a whitelisted path if they have run the host setup, and
//! otherwise the one bundled in the flatpak, which works but prompts for a
//! password every time. See `host_helper_path`.
//!
//! Every apply is visible to the user as a brief flicker, so this module also
//! records what is currently on screen ([`applied`] / [`record_applied`]) in the
//! session's runtime directory. Callers consult that record before acting, which
//! keeps them from re-applying — and flickering the screen a second time — a
//! tint one of the other processes has already put up. The record names the
//! displays that were lit as well as the tint, so plugging in a monitor or
//! waking one gets it tinted too; see [`Shown`].
//!
//! An apply that *didn't* happen is recorded there too, and shared for the same
//! reason: a refused password prompt is a fact about the user rather than about
//! whichever process was asking, so all of them have to hear about it. See
//! `backoff_path`.
//!
//! Which of those password prompts may appear at all is decided by who asked.
//! [`apply_now`] carries a change the user just made and may spend a prompt on
//! it; [`reconcile`] carries a verdict nobody asked for — a schedule boundary, a
//! resume, a snapshot loaded at startup — and may not. So an unset-up host is
//! quiet until someone touches a control, and the settings that outlive an
//! uninstall cannot put a dialog on the screen of their own accord. See
//! [`would_prompt`] and [`defer_without_setup`].
//!
//! [`reconcile`] also notices a resume from suspend, whose modeset drops the
//! gamma LUT we wrote, and discards the record so the tint is pushed again.
//! Every run mode reconciles, so this happens whether or not the daemon is the
//! one doing it.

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

/// Applies `state` whether or not the record already claims the screen shows it,
/// for changes the user asked for explicitly. Forcing matters when the record is
/// wrong — a modeset we couldn't detect wiped the LUT — because then toggling
/// the tint off and on again is the user's way out.
///
/// `requested_at` is when the user asked. It is what separates a change made in
/// ignorance of a refusal from one made in answer to it: this is the one path
/// that ignores the backoff, on the grounds that a person acting is worth more
/// than a timer, but that only holds for a person who has *seen* the refusal.
/// A request already queued when the prompt was cancelled was made before there
/// was anything to see, so it is answered by that same refusal rather than
/// spending a fresh prompt on it.
///
/// Blocks for as long as the helper runs (~1s: a VT bounce plus polkit).
fn apply_now(state: TintState, brightness: f32, requested_at: SystemTime) -> Outcome {
    with_apply_lock(|| {
        if outdated(state, brightness) {
            // Not a failure: the change that replaced this one is what the
            // screen should show, and its own apply will say whether it landed.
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
            // Some screens changed, so as far as the user can see the change
            // happened: don't undo their toggle. The rest is left to reconcile.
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
    /// The screen shows it, or as good as: another process put it up first, or
    /// some of the displays took it.
    Landed,
    /// The settings had moved on by the time it got the lock, so it was never
    /// tried. Like a request superseded in the queue, it says nothing about the
    /// screen, and the newer change's own apply answers for it.
    Overtaken,
    /// It didn't take, most often because the password prompt was dismissed.
    Failed,
}

/// Whether the stored settings no longer ask for `state` at `brightness`, so a
/// request for it has been overtaken by a newer change. Callers must hold the
/// apply lock, and must only ask about requests that came from the settings.
///
/// Every request is decided from the settings and queued after they are stored,
/// but it can then wait a long time for the lock: each apply is about a second
/// of fade, and every one of our processes queues its own. Spamming the toggle
/// or the shortcut used to line up one apply per press, across the applet, the
/// settings window, the daemon and each `--toggle` process, and the screen kept
/// flipping on and off for a minute or two after the last press. Checked once
/// the lock is held, all but the latest state fall away, so a burst of presses
/// costs at most the apply in flight plus one more.
///
/// Without a config store there is nothing newer to defer to, so nothing is
/// outdated.
fn outdated(state: TintState, brightness: f32) -> bool {
    let handler = config::handler();
    if handler.is_none() {
        return false;
    }
    let settings = config::Settings::load_from(&handler);
    let current = settings.tint_on().then_some(settings.temperature);
    superseded(current, settings.brightness as f32, state, brightness)
}

/// Whether the settings, now asking for `current` at `current_brightness`, have
/// moved on from a request for `state` at `brightness`.
///
/// Brightness only counts while tinted, as it does in [`Shown::new`]. Turning
/// off ignores it, so a slider moved while an off was waiting for the lock must
/// not cancel that off. Nothing else would take its place, since a brightness
/// change with the tint off applies nothing.
fn superseded(
    current: TintState,
    current_brightness: f32,
    state: TintState,
    brightness: f32,
) -> bool {
    current != state || (state.is_some() && current_brightness != brightness)
}

/// Whether another of our processes has already put `wanted` on the screen
/// since the user asked for it, so a forced apply would only repeat it.
///
/// This is the usual shape of a toggle with both GUIs open. The window that was
/// clicked stores the setting and queues its forced apply, the store wakes the
/// other window's config watcher, and that window's reconcile tends to reach the
/// apply lock first. It applies the new state and records it, and without this
/// check the forced apply then ran the same helper call a second time, costing
/// a second flicker for every flip.
///
/// Requiring the record to be newer than the request is what keeps forcing
/// useful. A record that is wrong because a modeset wiped the LUT was written
/// before the user asked, so toggling off and on still re-applies for real. A
/// record whose time can't be read counts as old, which errs toward applying.
///
/// Brightness is part of the match: a record of the same temperature at another
/// brightness is no answer to a brightness change.
fn answered_since(
    record: Option<Shown>,
    written: Option<SystemTime>,
    wanted: &Shown,
    requested_at: SystemTime,
) -> bool {
    record.as_ref() == Some(wanted) && written.is_some_and(|written| written >= requested_at)
}

/// Brings the displays in line with `state`, doing nothing if they already show
/// it. This is how a schedule boundary reaches the screen, so it runs on the
/// GUI tick as well as in the daemon — the app tints on schedule whenever *any*
/// of its processes is running, rather than only when the daemon is.
///
/// Also re-pushes the tint after a resume from suspend (see
/// [`discard_record_if_resumed`]) and when a display lights up or goes dark
/// (see [`Shown`]).
///
/// **Never prompts for a password.** Nobody asked for this apply — it is a
/// schedule boundary, a resume, or a snapshot loaded at startup — so there is
/// nobody owed a dialog, and quite possibly nobody at the screen at all. Without
/// the host setup under it this therefore stands down and reports
/// [`Reconcile::Pending`], leaving the first prompt to be spent by [`apply_now`]
/// on a change the user made with their own hands.
///
/// That is what keeps a reinstall quiet. The config lives in the user's own
/// `~/.config/cosmic` and outlives the flatpak, so a reinstalled app comes back
/// up holding settings that were fine under the previous install and have
/// nothing under them now — and putting them on the screen used to open a polkit
/// dialog seconds after startup, with nothing on screen to say what had asked
/// for it.
///
/// Blocks like [`apply_now`] when there is work to do.
pub fn reconcile(state: TintState, brightness: f32) -> Reconcile {
    with_apply_lock(|| {
        // Before trusting the record, check whether a suspend has invalidated it.
        discard_record_if_resumed();
        // Re-read inside the lock: another of our processes may have applied
        // this very state while we were waiting for it.
        let wanted = Shown::now(state, brightness);
        // Every tick, so that a change is timed from when it happened, even one
        // that needed no apply.
        let settled = displays_settled(&wanted.displays);
        let record = applied();
        if record.as_ref() == Some(&wanted) {
            return Reconcile::UpToDate;
        }
        // A stale request is not ours to apply: whoever changed the settings
        // queued the newer state, and the next tick re-reads them anyway.
        if outdated(state, brightness) {
            return Reconcile::UpToDate;
        }
        // Do not bounce the VT to apply a schedule change while every display is
        // asleep. The bounce wakes the panel (logind revokes the compositor's
        // DRM master and, on switch-back, cosmic-comp re-modesets with DPMS on),
        // and because nothing reports that wake as activity, cosmic-idle never
        // re-arms its timer and the panel stays lit until real input arrives.
        // Deferring until a display is awake means there is nothing to wake and
        // nothing to strand; the reconcile tick retries, and a resume re-pushes
        // via discard_record_if_resumed.
        // Only defers when *every* connected display is off, so a closed lid
        // with an external monitor still applies to the monitor.
        if every_connected_display_asleep() {
            // Logged once per stretch of sleep, not on every tick: a display
            // can stay asleep all night.
            log_once(
                &DEFERRING_WHILE_ASLEEP,
                "deferring an unasked apply: every connected display is asleep",
            );
            // Note that the displays went dark, keeping the tint the record
            // already had. A display that comes back on can come up without its
            // tint, and the record is how the wake gets noticed: without this
            // it still listed the displays from before, so waking them all at
            // once matched it and nothing re-applied.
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
        // Asked here rather than at the top because this is the only branch that
        // can reach pkexec: a screen that already matches, or a state we are
        // backing off from, pays nothing for the question.
        if would_prompt() {
            // Once per stretch, like the deferral above: for a user outside the
            // rule's groups this is every tick, all session long.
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
            // A display going away leaves the others as they were, so there is
            // nothing to apply. A bounce right after an unplug, while the
            // compositor was still tearing that output down, is what left
            // cosmic-comp without its GPU on a hybrid laptop.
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
            // One try per change. A retry is another VT bounce, and a display
            // still coming up is the worst time for one. The next change, or
            // the user's next toggle, tries again.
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

/// Outcome of a [`reconcile`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reconcile {
    /// The displays already showed the wanted state; nothing was done.
    UpToDate,
    /// The wanted state was applied.
    Applied,
    /// Not applied: the attempt failed, we are still backing off from an
    /// earlier failure, applying would prompt for a password, or every
    /// connected display is asleep. Worth trying again later.
    Pending,
}

/// Set while [`reconcile`] is holding off because every display is asleep, so
/// the deferral is logged once rather than on every tick.
static DEFERRING_WHILE_ASLEEP: AtomicBool = AtomicBool::new(false);

/// Set while [`reconcile`] is holding off because applying would prompt, so that
/// is logged once rather than on every tick.
static DEFERRING_FOR_PASSWORD: AtomicBool = AtomicBool::new(false);

/// [`apply_now`] on the calling thread, for a change asked for from the command
/// line. There is no event loop to keep responsive there, and the caller needs
/// the outcome before it exits. Returns whether the apply landed.
pub fn apply(state: TintState, brightness: f32) -> bool {
    // Overtaken counts as done here. The change that overtook it came from
    // somewhere else, which applies it on its own account.
    apply_now(state, brightness, SystemTime::now()) != Outcome::Failed
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::time::Duration;

    /// The two-window toggle: the other window applied the state after the click
    /// and recorded it, so the clicked window's forced apply has nothing to add.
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

    /// The race the audit found: another process recorded the same temperature
    /// after the ask, but at the old brightness. That is not this change.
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

    /// A record from before the click may be wrong, since a modeset can wipe the
    /// LUT without our knowing, and forcing is how the user puts that right.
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

    /// A fresh record of some other state is no answer to this request.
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

    /// An off still waiting for the lock is the latest word on the screen even
    /// if the brightness has moved since, because turning off ignores it. A
    /// tint at the old brightness has been overtaken, though.
    #[test]
    fn only_a_tint_is_overtaken_by_a_brightness_change() {
        assert!(!superseded(None, 0.8, None, 1.0));
        assert!(superseded(Some(4000), 0.8, Some(4000), 1.0));
        assert!(!superseded(Some(4000), 0.8, Some(4000), 0.8));
        assert!(superseded(None, 1.0, Some(4000), 1.0));
        assert!(superseded(Some(4000), 1.0, None, 1.0));
    }

    /// A fixed, arbitrary "now" for the backoff tests, so they read the same
    /// whenever they run.
    pub(super) fn t0() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_753_000_000)
    }
}
