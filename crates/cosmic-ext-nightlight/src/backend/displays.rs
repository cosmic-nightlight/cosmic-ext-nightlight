// SPDX-License-Identifier: MPL-2.0

//! Which displays are connected and lit, read from sysfs.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::record::{modified, runtime_file};

const SYSFS_DRM: &str = "/sys/class/drm";

/// How no lit displays is written, since an empty field would not parse.
pub(super) const NO_DISPLAYS: &str = "-";

/// A connector with something plugged into it.
struct Display {
    /// The connector's name, like `card1-eDP-1`.
    name: String,
    /// Its power state. Only `Off` is dark.
    dpms: String,
}

impl Display {
    fn asleep(&self) -> bool {
        self.dpms == "Off"
    }
}

/// The connected displays, from world-readable attributes that never wake a
/// GPU. Empty if sysfs can't be read.
fn connected_displays(sysfs: &Path) -> Vec<Display> {
    let Ok(entries) = std::fs::read_dir(sysfs) else {
        return Vec::new();
    };
    let mut displays = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        let Some(name) = dir.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        // Connectors are `card0-eDP-1`. The bare `card0` is the GPU itself.
        if !(name.starts_with("card") && name.contains('-')) {
            continue;
        }
        if sysfs_trim(&dir.join("status")).as_deref() == Some("connected") {
            displays.push(Display {
                name: name.to_owned(),
                dpms: sysfs_trim(&dir.join("dpms")).unwrap_or_default(),
            });
        }
    }
    displays
}

/// Whether to hold off an unasked apply because every connected display is
/// already asleep. See the deferral in `reconcile` for why.
///
/// No displays at all counts as awake, so an unreadable sysfs never silently
/// suppresses a tint.
pub(super) fn every_connected_display_asleep() -> bool {
    all_asleep(&connected_displays(Path::new(SYSFS_DRM)))
}

fn all_asleep(displays: &[Display]) -> bool {
    !displays.is_empty() && displays.iter().all(Display::asleep)
}

/// The connected displays that are awake, as stored in `Shown::displays`.
pub(super) fn lit_displays() -> String {
    let lit = connected_displays(Path::new(SYSFS_DRM))
        .into_iter()
        .filter(|display| !display.asleep())
        .map(|display| display.name)
        .collect();
    lit_displays_from(lit)
}

/// [`lit_displays`] from connector names, split out so it can be tested.
pub(super) fn lit_displays_from(mut names: Vec<String>) -> String {
    if names.is_empty() {
        return NO_DISPLAYS.to_owned();
    }
    names.sort();
    names.join(",")
}

/// Whether `now` has a lit display that `before` did not, both as
/// [`lit_displays`] gives them.
pub(super) fn displays_added(before: &str, now: &str) -> bool {
    let before: Vec<&str> = before.split(',').collect();
    now.split(',')
        .any(|display| display != NO_DISPLAYS && !before.contains(&display))
}

/// How long the lit displays must stay the same before a new one is tinted.
///
/// Plugging in a monitor changes the set several times over a few seconds, as
/// it connects and then wakes, and cosmic-comp is setting the output up all
/// the while. A VT bounce in that window can make it lose the GPU for good: on
/// an Intel and NVIDIA laptop every screen went black until a reboot. 30
/// seconds is two reconcile ticks.
const DISPLAYS_SETTLE: Duration = Duration::from_secs(30);

/// Whether the lit displays have been `lit` for at least [`DISPLAYS_SETTLE`],
/// noting `lit` as the current set if it is a change.
///
/// Kept in a file rather than in memory, because the panel restarts its applets
/// when a monitor is plugged in. A fresh applet would otherwise see the new set
/// for the first time and apply straight away, in the middle of the setup this
/// waits out. The file's mtime is when the set last changed.
///
/// Callers must hold the apply lock.
pub(super) fn displays_settled(lit: &str) -> bool {
    let Some(path) = displays_path() else {
        // Nowhere to keep the time. Applying at once is how this behaved
        // before it waited at all.
        return true;
    };
    if std::fs::read_to_string(&path).is_ok_and(|seen| seen == lit) {
        // An mtime we can't read, or one in the future after the clock was set
        // back, counts as settled, so the wait can't get stuck.
        return modified(&path)
            .and_then(|changed| changed.elapsed().ok())
            .is_none_or(|elapsed| elapsed >= DISPLAYS_SETTLE);
    }
    std::fs::write(&path, lit).is_err()
}

/// Path of the file [`displays_settled`] keeps the lit displays in.
fn displays_path() -> Option<PathBuf> {
    runtime_file("cosmic-nightlight-displays")
}

/// Reads a sysfs attribute and trims it, or `None` if unreadable.
fn sysfs_trim(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(dpms: &str) -> Display {
        Display {
            name: "card1-eDP-1".to_owned(),
            dpms: dpms.to_owned(),
        }
    }

    /// A closed lid (eDP asleep) with an external monitor lit must still apply
    /// to the monitor, so one awake display is enough to proceed.
    #[test]
    fn one_awake_display_is_enough_to_apply() {
        assert!(!all_asleep(&[display("Off"), display("On")]));
    }

    #[test]
    fn all_connected_displays_off_defers() {
        assert!(all_asleep(&[display("Off"), display("Off")]));
    }

    /// An empty port can read `Off` too, and must not count as a display.
    #[test]
    fn only_connected_connectors_are_displays() {
        let sysfs = std::env::temp_dir().join(format!(
            "cosmic-ext-nightlight-sysfs-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&sysfs);
        for (connector, status, dpms) in [
            ("card1-eDP-1", "connected\n", "On\n"),
            ("card1-HDMI-A-1", "disconnected\n", "Off\n"),
            // Not connectors.
            ("card1", "connected\n", "On\n"),
            ("renderD128", "connected\n", "On\n"),
        ] {
            let dir = sysfs.join(connector);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("status"), status).unwrap();
            std::fs::write(dir.join("dpms"), dpms).unwrap();
        }

        let displays = connected_displays(&sysfs);
        std::fs::remove_dir_all(&sysfs).unwrap();

        assert_eq!(displays.len(), 1);
        assert_eq!(displays[0].name, "card1-eDP-1");
        assert!(!displays[0].asleep());
    }

    /// No connected connector at all (an absent or unreadable sysfs) fails
    /// open so a tint is never silently lost.
    #[test]
    fn no_connectors_at_all_does_not_defer() {
        assert!(connected_displays(Path::new("/nonexistent")).is_empty());
        assert!(!all_asleep(&[]));
    }

    /// Only `Off` counts as asleep. `Standby`/`Suspend`/`PreAuth` are not fully
    /// dark, so we do not treat them as a reason to defer.
    #[test]
    fn a_non_off_power_state_counts_as_awake() {
        for state in ["Standby", "Suspend", "PreAuth", "On", ""] {
            assert!(
                !all_asleep(&[display(state)]),
                "{state} should not read as asleep"
            );
        }
    }

    /// Unplugging needs no apply: the other displays keep their tint.
    #[test]
    fn only_a_new_display_counts_as_added() {
        assert!(displays_added("card1-eDP-1", "card0-HDMI-A-1,card1-eDP-1"));
        assert!(displays_added("-", "card1-eDP-1"));
        assert!(!displays_added("card0-HDMI-A-1,card1-eDP-1", "card1-eDP-1"));
        assert!(!displays_added("card1-eDP-1", "-"));
        assert!(!displays_added("card1-eDP-1", "card1-eDP-1"));
    }
}
