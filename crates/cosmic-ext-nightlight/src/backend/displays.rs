// SPDX-License-Identifier: MPL-2.0

//! Which displays are connected and lit, read from sysfs.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::record::{modified, runtime_file};

const SYSFS_DRM: &str = "/sys/class/drm";

/// Written when no display is lit, since the field can't be empty.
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

/// The connected displays, or none if sysfs can't be read. Reading these files
/// never wakes a GPU.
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

/// Whether there are displays and all of them are asleep. Not being able to
/// tell counts as awake, so the tint is never held back by mistake.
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

pub(super) fn lit_displays_from(mut names: Vec<String>) -> String {
    if names.is_empty() {
        return NO_DISPLAYS.to_owned();
    }
    names.sort();
    names.join(",")
}

/// Whether `now` lists a display that `before` did not.
pub(super) fn displays_added(before: &str, now: &str) -> bool {
    let before: Vec<&str> = before.split(',').collect();
    now.split(',')
        .any(|display| display != NO_DISPLAYS && !before.contains(&display))
}

/// How long the lit displays must stay the same before a new one is tinted.
///
/// A monitor takes a few seconds to connect and wake. A VT bounce during that
/// made cosmic-comp lose the GPU on an Intel and NVIDIA laptop, and every screen
/// stayed black until a reboot.
const DISPLAYS_SETTLE: Duration = Duration::from_secs(30);

/// Whether the lit displays have been `lit` for [`DISPLAYS_SETTLE`].
///
/// Kept in a file because the panel restarts its applets when a monitor is
/// plugged in. Callers must hold the apply lock.
pub(super) fn displays_settled(lit: &str) -> bool {
    let Some(path) = displays_path() else {
        return true;
    };
    if std::fs::read_to_string(&path).is_ok_and(|seen| seen == lit) {
        // A clock set back must not leave us waiting forever.
        return modified(&path)
            .and_then(|changed| changed.elapsed().ok())
            .is_none_or(|elapsed| elapsed >= DISPLAYS_SETTLE);
    }
    std::fs::write(&path, lit).is_err()
}

fn displays_path() -> Option<PathBuf> {
    runtime_file("cosmic-nightlight-displays")
}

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

    /// A closed lid beside a lit external monitor.
    #[test]
    fn one_awake_display_is_enough_to_apply() {
        assert!(!all_asleep(&[display("Off"), display("On")]));
    }

    #[test]
    fn all_connected_displays_off_defers() {
        assert!(all_asleep(&[display("Off"), display("Off")]));
    }

    /// Empty ports can read `Off` too.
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

    #[test]
    fn no_connectors_at_all_does_not_defer() {
        assert!(connected_displays(Path::new("/nonexistent")).is_empty());
        assert!(!all_asleep(&[]));
    }

    #[test]
    fn a_non_off_power_state_counts_as_awake() {
        for state in ["Standby", "Suspend", "PreAuth", "On", ""] {
            assert!(
                !all_asleep(&[display(state)]),
                "{state} should not read as asleep"
            );
        }
    }

    #[test]
    fn only_a_new_display_counts_as_added() {
        assert!(displays_added("card1-eDP-1", "card0-HDMI-A-1,card1-eDP-1"));
        assert!(displays_added("-", "card1-eDP-1"));
        assert!(!displays_added("card0-HDMI-A-1,card1-eDP-1", "card1-eDP-1"));
        assert!(!displays_added("card1-eDP-1", "-"));
        assert!(!displays_added("card1-eDP-1", "card1-eDP-1"));
    }
}
