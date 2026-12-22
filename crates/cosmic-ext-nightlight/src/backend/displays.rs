// SPDX-License-Identifier: MPL-2.0

//! Which displays are connected and lit, read from sysfs.

use std::path::PathBuf;
use std::time::Duration;

/// Whether to hold off an unasked apply because every connected display is
/// already asleep. See the deferral in `reconcile` for why.
///
/// Reads the world-readable `/sys/class/drm/<card>-<connector>/` attributes:
/// `status` to tell connected connectors from empty ports, `dpms` for the
/// panel's power state (`drivers/gpu/drm/drm_sysfs.c`, `DEVICE_ATTR_RO`). A
/// connector that has lost its CRTC reads `Off`
/// (`drivers/gpu/drm/drm_atomic_helper.c`, `disable_outputs`), which is how
/// smithay blanks.
///
/// Fails open: if sysfs is missing or unreadable we report "not asleep" and let
/// the apply proceed, so an unusual layout never silently suppresses a tint.
pub(super) fn every_connected_display_asleep() -> bool {
    let entries = match std::fs::read_dir("/sys/class/drm") {
        Ok(entries) => entries,
        Err(_) => return false,
    };
    let mut states = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        // Connector directories are `cardN-<connector>` (e.g. `card0-eDP-1`);
        // the bare `cardN` node has no dash and is not a connector.
        match dir.file_name().and_then(|n| n.to_str()) {
            Some(name) if name.starts_with("card") && name.contains('-') => {}
            _ => continue,
        }
        let status = match sysfs_trim(&dir.join("status")) {
            Some(status) => status,
            None => continue,
        };
        let connected = status == "connected";
        let dpms = sysfs_trim(&dir.join("dpms")).unwrap_or_default();
        states.push((connected, dpms));
    }
    every_connected_display_asleep_from(states)
}

/// The connectors with a display that is connected and not asleep, as stored in
/// `Shown::displays`. Read from the same world-readable sysfs attributes as
/// [`every_connected_display_asleep`], which never wake a GPU.
///
/// Unreadable sysfs gives `-`, the same as no displays, so it never causes an
/// apply by itself changing from one tick to the next.
pub(super) fn lit_displays() -> String {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return lit_displays_from(Vec::new());
    };
    let mut lit = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !(name.starts_with("card") && name.contains('-')) {
            continue;
        }
        let connected = sysfs_trim(&dir.join("status")).as_deref() == Some("connected");
        let asleep = sysfs_trim(&dir.join("dpms")).as_deref() == Some("Off");
        if connected && !asleep {
            lit.push(name.to_owned());
        }
    }
    lit_displays_from(lit)
}

/// [`lit_displays`] from connector names, split out so it can be tested.
pub(super) fn lit_displays_from(mut names: Vec<String>) -> String {
    if names.is_empty() {
        return "-".to_owned();
    }
    names.sort();
    names.join(",")
}

/// Whether `now` has a lit display that `before` did not, both as
/// [`lit_displays`] gives them.
pub(super) fn displays_added(before: &str, now: &str) -> bool {
    let before: Vec<&str> = before.split(',').collect();
    now.split(',')
        .any(|display| display != "-" && !before.contains(&display))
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
        return std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|changed| changed.elapsed().ok())
            .is_none_or(|elapsed| elapsed >= DISPLAYS_SETTLE);
    }
    if std::fs::write(&path, lit).is_err() {
        return true;
    }
    false
}

/// Path of the file [`displays_settled`] keeps the lit displays in.
fn displays_path() -> Option<PathBuf> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(PathBuf::from(runtime_dir).join("cosmic-nightlight-displays"))
}

/// Reads a sysfs attribute and trims it, or `None` if unreadable.
fn sysfs_trim(path: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
}

/// The decision, split from the sysfs read so it can be tested without a GPU.
///
/// `true` only when at least one connector is connected and *every* connected
/// one reports DPMS `Off`. A single lit display, such as an external monitor
/// beside a closed lid, returns `false` so the apply still lands on it. No
/// connected connector at all returns `false`, so an unreadable sysfs fails open.
fn every_connected_display_asleep_from(
    connectors: impl IntoIterator<Item = (bool, String)>,
) -> bool {
    let mut any_connected = false;
    for (connected, dpms) in connectors {
        if connected {
            any_connected = true;
            if dpms != "Off" {
                return false;
            }
        }
    }
    any_connected
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A closed lid (eDP asleep) with an external monitor lit must still apply
    /// to the monitor, so one awake display is enough to proceed.
    #[test]
    fn one_awake_display_is_enough_to_apply() {
        assert!(!every_connected_display_asleep_from([
            (true, "Off".to_string()),
            (true, "On".to_string()),
        ]));
    }

    #[test]
    fn all_connected_displays_off_defers() {
        assert!(every_connected_display_asleep_from([
            (true, "Off".to_string()),
            (true, "Off".to_string()),
        ]));
    }

    /// An empty port can read `Off` (some drivers report `On` instead); on its
    /// own it must not defer the apply, or a machine with nothing plugged in
    /// would never tint.
    #[test]
    fn disconnected_ports_do_not_count_as_asleep() {
        assert!(!every_connected_display_asleep_from([(
            false,
            "Off".to_string()
        )]));
    }

    /// No connected connector at all (an absent or unreadable sysfs) fails
    /// open so a tint is never silently lost.
    #[test]
    fn no_connectors_at_all_does_not_defer() {
        assert!(!every_connected_display_asleep_from([]));
    }

    /// Only `Off` counts as asleep. `Standby`/`Suspend`/`PreAuth` are not fully
    /// dark, so we do not treat them as a reason to defer.
    #[test]
    fn a_non_off_power_state_counts_as_awake() {
        for state in ["Standby", "Suspend", "PreAuth", "On"] {
            assert!(
                !every_connected_display_asleep_from([(true, state.to_string())]),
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
