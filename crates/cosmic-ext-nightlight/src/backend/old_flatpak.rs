// SPDX-License-Identifier: MPL-2.0

//! Clearing out the flatpak from before 0.7.0, which had another app ID.
//!
//! See "Replacing the flatpak from before 0.7.0" in docs/flatpak-design.md.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::thread;

use crate::config;

use super::host::{host_command, host_test, in_flatpak, stdout_of};
use super::record::{parse_shown, runtime_file};

/// Set up by the 0.6 flatpak to reset the screen when it is uninstalled.
const OLD_CLEANUP_UNIT: &str = "/etc/systemd/system/cosmic-nightlight-cleanup.path";

static RETIRING_OLD_FLATPAK: AtomicBool = AtomicBool::new(false);

/// Uninstalls the old flatpak in the background, if there is one.
///
/// Waits for the host setup to remove [`OLD_CLEANUP_UNIT`] first. Otherwise the
/// uninstall would blink the screen and clear the tint.
pub fn retire_old_flatpak() {
    if !in_flatpak() || !had_old_app_id() || old_flatpak_marker().is_some_and(|m| m.exists()) {
        return;
    }
    if RETIRING_OLD_FLATPAK.swap(true, Ordering::Relaxed) {
        return;
    }
    thread::spawn(|| {
        retire_old_flatpak_now();
        RETIRING_OLD_FLATPAK.store(false, Ordering::Relaxed);
    });
}

/// Whether to call the host setup an update. Anyone who used the old flatpak has
/// been through a setup before.
pub fn setup_is_update() -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    *ANSWER.get_or_init(|| in_flatpak() && had_old_app_id())
}

fn had_old_app_id() -> bool {
    crate::autostart::config_home().is_some_and(|home| had_old_app_id_in(&home))
}

fn had_old_app_id_in(config_home: &std::path::Path) -> bool {
    config_home.join("cosmic").join(config::OLD_APP_ID).is_dir()
}

/// Written once the old flatpak is gone, so we stop looking for it.
fn old_flatpak_marker() -> Option<PathBuf> {
    let data_home = std::env::var_os("XDG_DATA_HOME").filter(|dir| !dir.is_empty())?;
    Some(PathBuf::from(data_home).join("old-flatpak-retired"))
}

/// The installations that have the old flatpak, or `None` if we can't tell.
fn list_old_flatpak() -> Option<Vec<String>> {
    let listing = stdout_of(host_command("flatpak").args([
        "list",
        "--app",
        "--columns=application,installation",
    ]))?;
    Some(old_flatpak_installations(&listing))
}

fn retire_old_flatpak_now() {
    let Some(installations) = list_old_flatpak() else {
        return;
    };

    if installations.is_empty() {
        if let Some(marker) = old_flatpak_marker() {
            if let Some(dir) = marker.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(marker, "");
        }
        return;
    }
    if host_test("-f", OLD_CLEANUP_UNIT) {
        return;
    }

    let _ = host_command("flatpak")
        .args(["kill", config::OLD_APP_ID])
        .stderr(Stdio::null())
        .status();

    for installation in installations {
        let removed = host_command("flatpak")
            .args(["uninstall", "--noninteractive", "-y"])
            .arg("--delete-data")
            .arg(installation_flag(&installation))
            .arg(config::OLD_APP_ID)
            .stdout(Stdio::null())
            .status();
        // Another of our processes may have removed it first.
        let removed_elsewhere =
            || list_old_flatpak().is_some_and(|left| !left.contains(&installation));
        match removed {
            Ok(status) if status.success() => println!(
                "cosmic-ext-nightlight: removed the flatpak from before 0.7.0 ({installation})"
            ),
            Ok(_) | Err(_) if removed_elsewhere() => {}
            Ok(status) => eprintln!(
                "cosmic-ext-nightlight: could not remove the flatpak from before 0.7.0 \
                 ({installation}): {status}"
            ),
            Err(err) => eprintln!(
                "cosmic-ext-nightlight: could not remove the flatpak from before 0.7.0 \
                 ({installation}): {err}"
            ),
        }
    }
}

/// Reads the output of [`list_old_flatpak`]. The ID must match exactly, so no
/// other app is ever uninstalled.
fn old_flatpak_installations(listing: &str) -> Vec<String> {
    listing
        .lines()
        .filter_map(|line| {
            let mut columns = line.split('\t').map(str::trim);
            let application = columns.next()?;
            let installation = columns.next()?;
            (application == config::OLD_APP_ID && !installation.is_empty())
                .then(|| installation.to_string())
        })
        .collect()
}

fn installation_flag(installation: &str) -> String {
    match installation {
        "user" => "--user".to_string(),
        "system" => "--system".to_string(),
        custom => format!("--installation={custom}"),
    }
}

/// Whether the old flatpak left a tint on the screen. Its record is in a private
/// directory that only the host can see.
pub(super) fn old_flatpak_shows_tint() -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    *ANSWER.get_or_init(|| {
        if !in_flatpak() || !had_old_app_id() {
            return false;
        }
        let Some(record) = runtime_file(format!(
            ".flatpak/{}/xdg-run/cosmic-nightlight-shown",
            config::OLD_APP_ID
        )) else {
            return false;
        };
        stdout_of(host_command("cat").arg("--").arg(record))
            .and_then(|text| parse_shown(&text))
            .is_some_and(|shown| shown.state.is_some())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_old_app_id_is_found_for_removal() {
        let listing = "io.github.cosmic_ext_nightlight\tuser\n\
                       io.github.cosmic_nightlight\tsystem\n\
                       io.github.cosmic_nightlight.Other\tuser\n\
                       org.mozilla.firefox\tsystem\n\
                       io.github.cosmic_nightlight\tuser\n\
                       io.github.cosmic_nightlight\textra-drive\n";
        assert_eq!(
            old_flatpak_installations(listing),
            ["system", "user", "extra-drive"]
        );
        assert!(old_flatpak_installations("io.github.cosmic_ext_nightlight\tuser\n").is_empty());
        assert!(old_flatpak_installations("").is_empty());
        assert!(old_flatpak_installations("io.github.cosmic_nightlight\n").is_empty());
    }

    #[test]
    fn each_installation_gets_its_own_flag() {
        assert_eq!(installation_flag("user"), "--user");
        assert_eq!(installation_flag("system"), "--system");
        assert_eq!(
            installation_flag("extra-drive"),
            "--installation=extra-drive"
        );
    }

    #[test]
    fn old_app_id_detection_requires_a_directory() {
        let root = std::env::temp_dir().join(format!(
            "cosmic-ext-nightlight-old-app-id-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let cosmic_dir = root.join("cosmic");
        std::fs::create_dir_all(&cosmic_dir).unwrap();

        assert!(!had_old_app_id_in(&root));

        let old_path = cosmic_dir.join(config::OLD_APP_ID);
        std::fs::write(&old_path, "").unwrap();
        assert!(!had_old_app_id_in(&root));

        std::fs::remove_file(&old_path).unwrap();
        std::fs::create_dir_all(&old_path).unwrap();
        assert!(had_old_app_id_in(&root));

        std::fs::remove_dir_all(&root).unwrap();
    }
}
