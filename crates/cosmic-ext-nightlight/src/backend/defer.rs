// SPDX-License-Identifier: MPL-2.0

//! Holding back stored settings that the host cannot act on yet.
//!
//! Settings outlive an uninstall, so a reinstalled flatpak can start with a
//! schedule or a tint that it has no way to apply without a password.

use crate::config;

use super::lock::apply_in_flight;
use super::old_flatpak::old_flatpak_shows_tint;
use super::record::applied;
use super::setup::{host_setup, HostSetup};

/// Holds back the schedule and any forced tint until the host setup is done.
pub fn defer_without_setup(
    handler: &Option<cosmic::cosmic_config::Config>,
    settings: &mut config::Settings,
) {
    // Checked once, since it costs several commands on the host.
    let ready = settings_deliverable(host_setup());
    defer_schedule(handler, settings, ready);
    drop_undeliverable_override(handler, settings, ready);
}

/// Whether the host can act on the stored settings.
///
/// An outdated setup counts. After an update the old applet keeps running and
/// restores the schedule, so holding it back here would have the two undoing
/// each other on every tick.
fn settings_deliverable(setup: HostSetup) -> bool {
    setup != HostSetup::Needed
}

/// Sets the schedule aside while there is no setup, and brings it back after.
/// Otherwise it would ask for a password at sunset with nobody there.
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

/// Turns off a forced tint that can't be applied, so the toggle matches the
/// screen. Not brought back later, since it was only about that moment.
fn drop_undeliverable_override(
    handler: &Option<cosmic::cosmic_config::Config>,
    settings: &mut config::Settings,
    ready: bool,
) {
    if !undeliverable_override(ready, settings.tint_override) {
        return;
    }
    // Check the lock before the record. While the user is typing their password
    // the tint is stored but not recorded yet, and must not be taken away.
    if apply_in_flight() {
        return;
    }
    // The tint can be up without a setup, if the user entered their password for
    // it.
    if applied().is_some_and(|shown| shown.state.is_some()) {
        return;
    }
    if old_flatpak_shows_tint() {
        return;
    }

    settings.tint_override = config::Override::Auto;
    config::store_override(handler, config::Override::Auto);
}

fn undeliverable_override(ready: bool, tint_override: config::Override) -> bool {
    !ready && tint_override == config::Override::On
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScheduleDeferral {
    schedule: config::Schedule,
    deferred: Option<config::Schedule>,
}

/// What to store, or `None` if nothing should change. Writing on every tick would
/// wake our other processes.
fn deferral(
    ready: bool,
    schedule: config::Schedule,
    deferred: Option<config::Schedule>,
) -> Option<ScheduleDeferral> {
    if !ready {
        (schedule != config::Schedule::Manual).then_some(ScheduleDeferral {
            schedule: config::Schedule::Manual,
            deferred: Some(schedule),
        })
    } else {
        // A schedule that is already set was picked more recently than the one
        // set aside.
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

    #[test]
    fn a_settled_schedule_writes_nothing() {
        assert_eq!(deferral(false, Schedule::Manual, None), None);
        assert_eq!(deferral(true, Schedule::Solar, None), None);
        assert_eq!(deferral(true, Schedule::Manual, None), None);
    }

    #[test]
    fn a_parked_schedule_survives_ticks_without_a_setup() {
        assert_eq!(
            deferral(false, Schedule::Manual, Some(Schedule::Solar)),
            None
        );
    }

    #[test]
    fn a_force_on_without_a_setup_is_dropped() {
        assert!(undeliverable_override(false, config::Override::On));
    }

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
