// SPDX-License-Identifier: MPL-2.0

//! Holding back stored settings that the host cannot act on yet.

use crate::config;

use super::lock::apply_in_flight;
use super::old_flatpak::old_flatpak_shows_tint;
use super::record::applied;
use super::setup::{host_setup, HostSetup};

/// Stands the stored settings down to what the host can actually deliver:
/// parking a schedule with no setup under it until the setup lands, and dropping
/// a force-on the same missing setup makes undeliverable.
///
/// Both exist because the config outlives the app. It lives in the user's own
/// `~/.config/cosmic`, which survives uninstalling the flatpak, so reinstalling
/// brings back settings that were fine under the previous install and have
/// nothing underneath them now.
///
/// Every run mode does this on its tick, next to [`config::expire_override`], so
/// it happens whichever part of the app is running.
pub fn defer_without_setup(
    handler: &Option<cosmic::cosmic_config::Config>,
    settings: &mut config::Settings,
) {
    // One probe for both halves. Unset-up it costs round trips out of the
    // sandbox, and asking twice a tick would double them for one answer.
    let ready = settings_deliverable(host_setup());
    defer_schedule(handler, settings, ready);
    drop_undeliverable_override(handler, settings, ready);
}

/// Whether the stored settings have a host setup under them, for
/// [`defer_without_setup`].
///
/// Only a host with no setup at all stands them down. An outdated one keeps
/// them, because a flatpak update leaves the instances that were already
/// running on the old build: the panel applet above all, which cosmic-panel
/// does not restart. That build reads the same helper as current, since it
/// speaks the old contract, and restores whatever this one parks. Parking here
/// set the two flipping the schedule between manual and its own value on every
/// tick, and each time it read as manual the old applet cleared the screen and
/// put the tint back a moment later.
///
/// Keeping them costs nothing the parking was protecting against. An outdated
/// host still holds every unasked apply back, as `would_prompt` treats
/// anything but [`HostSetup::Ready`] as a password prompt, so a schedule left
/// in place cannot prompt at sunset. It also hands back a schedule an earlier
/// build parked on an outdated host, as the deferral already does once the
/// setup lands.
fn settings_deliverable(setup: HostSetup) -> bool {
    setup != HostSetup::Needed
}

/// Parks a schedule that has no host setup under it, and restores it once the
/// setup lands.
///
/// A schedule is the one setting that acts while nobody is watching, which makes
/// it the one that must not outlive the helper that lets it act silently.
/// Choosing a schedule in the settings window is already gated on the setup, but
/// a schedule can also arrive *already stored* — see [`defer_without_setup`] —
/// and left alone it would fire a password prompt at sunset with the user away
/// from the screen, exactly what the setup exists to prevent.
///
/// So the schedule drops to `Manual` and is remembered rather than discarded: the
/// user gets their schedule back when the setup completes instead of having to
/// notice it was silently turned off and pick it again.
fn defer_schedule(
    handler: &Option<cosmic::cosmic_config::Config>,
    settings: &mut config::Settings,
    ready: bool,
) {
    let Some(next) = deferral(ready, settings.schedule, settings.deferred_schedule) else {
        return;
    };

    settings.schedule = next.schedule;
    settings.deferred_schedule = next.deferred;
    config::store_schedule(handler, next.schedule);
    config::store_deferred_schedule(handler, next.deferred);
}

/// Drops a stored force-on the host has no way to act on, so the app comes up
/// describing the screen the user is actually looking at.
///
/// An override survives an uninstall exactly as a schedule does, and a reinstall
/// inherits it the same way. `reconcile` will not spend a password prompt
/// putting it back up, which is what keeps the reinstall quiet — but left
/// standing it would leave the applet showing a moon over an untinted screen,
/// and a toggle offering to turn *off* a night light that was never on. That
/// click goes through `apply_now`, which does prompt, so the stale setting
/// would have cost a password prompt after all, just later and for no change.
///
/// Unlike the schedule this is dropped rather than parked. An override is a
/// decision about *right now*, taken in a session that has since ended; handing
/// it back at the end of a setup hours later is not what its owner asked for,
/// and by then they will have set whatever they meant with the toggle anyway.
fn drop_undeliverable_override(
    handler: &Option<cosmic::cosmic_config::Config>,
    settings: &mut config::Settings,
    ready: bool,
) {
    // The free test first, so a settled tick — which is every tick but the one
    // that changes something — reaches neither the lock nor the record.
    if !undeliverable_override(ready, settings.tint_override) {
        return;
    }
    // Then the lock, and only then the record, in that order. An apply in flight
    // is one the user is answering for as we ask: its override was written by a
    // toggle a moment ago and its record is not written yet, so the test below
    // would read it as stale state and take the tint away from under someone
    // part-way through typing a password for it. Asking the lock first also
    // closes the gap the other way round, since an applier holds it across its
    // own `record_applied` — a lock that is free means the record it wrote is
    // already there to be read.
    if apply_in_flight() {
        return;
    }
    // A tint already on screen is the one thing that makes a force-on
    // deliverable without the setup, and it is reachable: a host the setup
    // cannot write to — `/usr/local` read-only, say — falls back to the bundled
    // helper, which works and charges a password prompt per change. Someone who
    // has just paid one to warm their screen must not have it taken away on the
    // next tick, and be charged a second prompt to put it back.
    if applied().is_some_and(|shown| shown.state.is_some()) {
        return;
    }
    // The same goes for a tint the flatpak from before 0.7.0 put up. Its record
    // is out of sight of `applied`, so without this everyone who upgraded with
    // the tint forced on had it turned off before they had finished the setup.
    if old_flatpak_shows_tint() {
        return;
    }

    settings.tint_override = config::Override::Auto;
    config::store_override(handler, config::Override::Auto);
}

/// Whether a stored override asks for something this host has no way to deliver.
///
/// Only a force-*on* ever does. `Off` and `Auto` ask for nothing privileged that
/// the schedule deferral above hasn't already covered, and `Auto` is the value
/// the drop writes — rewriting it would have every tick waking the config watch
/// in the other two processes.
///
/// Split from the config writes, and from the two records the caller consults
/// around it, so the rule can be tested without a host to probe or a store to
/// write to.
fn undeliverable_override(ready: bool, tint_override: config::Override) -> bool {
    !ready && tint_override == config::Override::On
}

/// The schedule and its parked companion after a deferral pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScheduleDeferral {
    schedule: config::Schedule,
    deferred: Option<config::Schedule>,
}

/// What [`defer_schedule`] should write, or `None` when the two values already
/// agree with the host — which is every tick but the one that changes something,
/// so the common path writes nothing.
///
/// Split from the config writes so the decision can be tested without a host to
/// probe or a config store to write to.
fn deferral(
    ready: bool,
    schedule: config::Schedule,
    deferred: Option<config::Schedule>,
) -> Option<ScheduleDeferral> {
    if !ready {
        // Park whatever is live. If something was parked already, the live
        // schedule is the more recent intent and replaces it.
        (schedule != config::Schedule::Manual).then_some(ScheduleDeferral {
            schedule: config::Schedule::Manual,
            deferred: Some(schedule),
        })
    } else {
        // Hand the parked schedule back, unless one is live already. That one
        // was picked since, in the settings window that ran the setup, so it is
        // the more recent intent, and restoring the parked one over it would
        // undo the user's choice on the next tick.
        deferred.map(|parked| ScheduleDeferral {
            schedule: if schedule == config::Schedule::Manual {
                parked
            } else {
                schedule
            },
            deferred: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::config::Schedule;

    /// The reinstall case: the config outlives the flatpak, so a schedule comes
    /// back with no helper under it and must not be left standing to prompt for
    /// a password at sunset with nobody there.
    #[test]
    fn a_schedule_without_a_setup_is_parked_not_dropped() {
        assert_eq!(
            deferral(false, Schedule::Solar, None),
            Some(ScheduleDeferral {
                schedule: Schedule::Manual,
                deferred: Some(Schedule::Solar),
            })
        );
    }

    /// Both scheduled modes make the same promise — to change the screen while
    /// nobody is watching — so both need the setup and both get parked without
    /// it. Only `Manual`, which acts on a click that someone is present for, can
    /// run unset-up.
    #[test]
    fn every_scheduled_mode_needs_the_setup() {
        for schedule in [Schedule::Solar, Schedule::Custom] {
            assert_eq!(
                deferral(false, schedule, None),
                Some(ScheduleDeferral {
                    schedule: Schedule::Manual,
                    deferred: Some(schedule),
                }),
                "{schedule:?} should be parked without a setup"
            );
            assert_eq!(
                deferral(true, schedule, None),
                None,
                "{schedule:?} should be left alone once set up"
            );
        }
    }

    /// The parked schedule is the user's, so completing the setup gives it back
    /// rather than making them notice it was turned off and pick it again.
    #[test]
    fn completing_the_setup_restores_the_parked_schedule() {
        assert_eq!(
            deferral(true, Schedule::Manual, Some(Schedule::Solar)),
            Some(ScheduleDeferral {
                schedule: Schedule::Solar,
                deferred: None,
            })
        );
    }

    /// Picking a schedule while unset-up runs the setup, and the pick is stored
    /// once it lands. A schedule parked before then must not replace it.
    #[test]
    fn a_schedule_picked_during_the_setup_beats_the_parked_one() {
        assert_eq!(
            deferral(true, Schedule::Solar, Some(Schedule::Custom)),
            Some(ScheduleDeferral {
                schedule: Schedule::Solar,
                deferred: None,
            })
        );
    }

    /// Every tick runs this, so anything already settled must write nothing —
    /// otherwise each pass would rewrite the same keys and wake the config watch
    /// in the other two processes.
    #[test]
    fn a_settled_schedule_writes_nothing() {
        assert_eq!(deferral(false, Schedule::Manual, None), None);
        assert_eq!(deferral(true, Schedule::Solar, None), None);
        assert_eq!(deferral(true, Schedule::Manual, None), None);
    }

    /// A parked schedule stays parked for as long as the setup is missing; it is
    /// only the live schedule that gets taken away.
    #[test]
    fn a_parked_schedule_survives_ticks_without_a_setup() {
        assert_eq!(
            deferral(false, Schedule::Manual, Some(Schedule::Solar)),
            None
        );
    }

    /// The other half of the reinstall case, and the one that was missed. A
    /// force-on outlives the flatpak just as a schedule does, and the schedule
    /// deferral above does nothing about it — so the app came back up with the
    /// night light "on", reconciled the screen against it seconds after startup,
    /// and put a password prompt in front of whoever happened to be working.
    #[test]
    fn a_force_on_without_a_setup_is_dropped() {
        assert!(undeliverable_override(false, config::Override::On));
    }

    /// Only a force-on is undeliverable. `Off` asks for nothing privileged that
    /// the schedule deferral hasn't already covered, and `Auto` is the value
    /// this drops *to* — rewriting it would have every tick waking the config
    /// watch in the other two processes.
    #[test]
    fn nothing_else_is_ever_dropped() {
        for tint_override in [config::Override::Auto, config::Override::Off] {
            assert!(
                !undeliverable_override(false, tint_override),
                "{tint_override:?} should survive an unset-up host"
            );
        }
        for tint_override in [
            config::Override::Auto,
            config::Override::On,
            config::Override::Off,
        ] {
            assert!(
                !undeliverable_override(true, tint_override),
                "a set-up host delivers {tint_override:?}"
            );
        }
    }

    /// Only a host with no setup at all stands the settings down. Parking on an
    /// outdated host fought the applet still running the build from before a
    /// flatpak update, which reads the same helper as current and restores the
    /// schedule, so the two flipped it on every tick and blinked the screen.
    #[test]
    fn an_outdated_helper_keeps_the_stored_settings() {
        assert!(settings_deliverable(HostSetup::Ready));
        assert!(settings_deliverable(HostSetup::Outdated));
        assert!(!settings_deliverable(HostSetup::Needed));
        assert_eq!(
            deferral(
                settings_deliverable(HostSetup::Outdated),
                Schedule::Manual,
                Some(Schedule::Custom),
            ),
            Some(ScheduleDeferral {
                schedule: Schedule::Custom,
                deferred: None,
            }),
            "a schedule an earlier build parked comes back"
        );
    }
}
