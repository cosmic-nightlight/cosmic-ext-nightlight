// SPDX-License-Identifier: MPL-2.0

//! Finding the helper on the host, and the one-time setup that installs it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use super::backoff::{clear_backoff, note_auth_refusal, refused_since};
use super::helper::{PKEXEC_DISMISSED, PKEXEC_NOT_AUTHORIZED};
use super::host::{bundled_host_path, host_command, host_test, in_flatpak, stdout_of};
use super::lock::{locked, with_apply_lock};
use super::old_flatpak::retire_old_flatpak;

/// Where the helper may be installed. The polkit rule allows exactly these
/// paths. Packages use the first, and `install.sh` and the flatpak the second.
pub(super) const HELPER_CANDIDATES: &[&str] = &[
    "/usr/bin/cosmic-ext-nightlight-helper",
    "/usr/local/bin/cosmic-ext-nightlight-helper",
];

/// Where the polkit rule may be installed.
const RULE_CANDIDATES: &[&str] = &[
    "/etc/polkit-1/rules.d/49-cosmic-ext-nightlight.rules",
    "/usr/share/polkit-1/rules.d/49-cosmic-ext-nightlight.rules",
];

const SETUP_INSTALLS_TO: &str = HELPER_CANDIDATES[1];

/// Whether the polkit rule is installed. If we can't tell, assume it is.
///
/// Debian-based systems don't let us look in `/etc/polkit-1/rules.d`. Taking that
/// for "missing" would run the setup, with a password prompt, on every change.
fn host_has_polkit_rule() -> bool {
    RULE_CANDIDATES
        .iter()
        .any(|path| may_have_rule(path, host_test))
}

/// Whether the rule is at `path`, or in a directory we can't look inside.
fn may_have_rule(path: &str, test: impl Fn(&str, &str) -> bool) -> bool {
    if test("-f", path) {
        return true;
    }
    let Some((dir, _)) = path.rsplit_once('/') else {
        return false;
    };
    test("-d", dir) && !test("-x", dir)
}

/// The helper found on the host.
enum HostHelper {
    /// Current, and at a path the polkit rule allows.
    Whitelisted(String),
    /// At an allowed path, but too old for the arguments we send.
    Outdated(String),
    /// Our own copy inside the flatpak. It works, but always asks for a password.
    Bundled(String),
    Missing,
}

fn probe_host_helper() -> HostHelper {
    let installed = HELPER_CANDIDATES
        .iter()
        .filter(|candidate| host_test("-x", candidate))
        .map(|candidate| (*candidate, host_helper_contract(candidate)));
    if let Some(found) = pick_installed_helper(installed) {
        return found;
    }
    match bundled_host_path("cosmic-ext-nightlight-helper") {
        Some(bundled) if host_test("-x", &bundled) => HostHelper::Bundled(bundled),
        _ => HostHelper::Missing,
    }
}

/// Picks the first helper that is current, or else the first one found.
///
/// An old `.deb` must not hide the copy our setup installed.
fn pick_installed_helper<'a>(
    found: impl IntoIterator<Item = (&'a str, Option<u32>)>,
) -> Option<HostHelper> {
    let mut first_outdated = None;
    for (path, contract) in found {
        if contract.is_some_and(|contract| contract >= nightlight_core::HELPER_CONTRACT) {
            return Some(HostHelper::Whitelisted(path.to_string()));
        }
        first_outdated.get_or_insert(path);
    }
    first_outdated.map(|path| HostHelper::Outdated(path.to_string()))
}

/// Only set once a [`HostHelper::Whitelisted`] helper is found. Anything else can
/// change as soon as the setup runs.
static HOST_HELPER: Mutex<Option<String>> = Mutex::new(None);

/// The helper to run from inside the flatpak.
pub(super) fn host_helper_path() -> String {
    if let Some(path) = locked(&HOST_HELPER).clone() {
        return path;
    }
    match probe_host_helper() {
        HostHelper::Whitelisted(path) => {
            *locked(&HOST_HELPER) = Some(path.clone());
            path
        }
        HostHelper::Outdated(path) | HostHelper::Bundled(path) => path,
        // Gives pkexec's error a path that makes sense outside the sandbox.
        HostHelper::Missing => SETUP_INSTALLS_TO.to_string(),
    }
}

/// Looks for the helper again next time. It may have been removed or replaced.
pub(super) fn forget_host_helper() {
    *locked(&HOST_HELPER) = None;
    HOST_SETUP_READY.store(false, Ordering::Relaxed);
}

/// What the GUI should offer the user about the host-side helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostSetup {
    /// Nothing to offer. Always the case outside a flatpak.
    Ready,
    /// Not set up, so every change asks for a password.
    Needed,
    /// Set up by an older version whose helper is now too old.
    Outdated,
}

/// Only `Ready` is remembered. Another of our processes can finish the setup, and
/// this one has to notice.
static HOST_SETUP_READY: AtomicBool = AtomicBool::new(false);

/// Whether to offer the user the one-time host setup.
pub fn host_setup() -> HostSetup {
    if HOST_SETUP_READY.load(Ordering::Relaxed) {
        return HostSetup::Ready;
    }
    let state = probe_host_setup();
    if state == HostSetup::Ready {
        HOST_SETUP_READY.store(true, Ordering::Relaxed);
        // The setup removes what the old flatpak's removal was waiting on.
        retire_old_flatpak();
    }
    state
}

fn probe_host_setup() -> HostSetup {
    // Packages install the helper along with the app.
    if !in_flatpak() {
        return HostSetup::Ready;
    }
    match probe_host_helper() {
        // The setup can install the helper and fail on the rule. Without the rule
        // every change still asks for a password.
        HostHelper::Whitelisted(_) if host_has_polkit_rule() => HostSetup::Ready,
        HostHelper::Outdated(_) if host_has_polkit_rule() => HostSetup::Outdated,
        HostHelper::Whitelisted(_)
        | HostHelper::Outdated(_)
        | HostHelper::Bundled(_)
        | HostHelper::Missing => HostSetup::Needed,
    }
}

/// Whether running the helper now would show a password prompt.
pub(super) fn would_prompt() -> bool {
    host_setup() != HostSetup::Ready || !in_passwordless_group()
}

/// Keep in step with `polkit/49-cosmic-ext-nightlight.rules`.
const PASSWORDLESS_GROUPS: [&str; 2] = ["sudo", "wheel"];

/// Whether the user is in one of [`PASSWORDLESS_GROUPS`]. Assumes so if `id` can't
/// tell us.
///
/// Looked up by name because polkit reads the group database, not the groups
/// this session started with.
fn in_passwordless_group() -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    *ANSWER.get_or_init(|| {
        let mut command = host_command("id");
        command.arg("-Gn");
        if let Ok(user) = std::env::var("USER") {
            command.arg("--").arg(user);
        }
        let Some(groups) = stdout_of(&mut command) else {
            return true;
        };
        let member = lists_a_passwordless_group(&groups);
        if !member {
            println!(
                "backend: not in sudo or wheel, so changes nobody asked for will wait rather than ask for a password"
            );
        }
        member
    })
}

fn lists_a_passwordless_group(groups: &str) -> bool {
    groups
        .split_whitespace()
        .any(|group| PASSWORDLESS_GROUPS.contains(&group))
}

/// The contract version the installed helper reports. Needs no password.
fn host_helper_contract(path: &str) -> Option<u32> {
    nightlight_core::parse_contract(&stdout_of(host_command(path).arg("--version"))?)
}

const PROMPT_DISMISSED: &str = "the password prompt was dismissed";

/// Installs the helper and polkit rule on the host, after one password prompt.
///
/// Holds the apply lock so two prompts can't be open at once. This blocks until
/// the prompt is answered, so don't call it from a window's own thread.
pub fn run_host_setup() -> Result<(), String> {
    if !in_flatpak() {
        return Err("the host setup applies to the flatpak build only".to_string());
    }
    // Before waiting for the lock. See [`refused_since`].
    let requested_at = SystemTime::now();
    let script = bundled_host_path("cosmic-ext-nightlight-setup")
        .ok_or("could not find the setup program inside the flatpak")?;

    with_apply_lock(|| {
        // The user may have dismissed another prompt while we waited.
        if refused_since(requested_at) {
            return Err(PROMPT_DISMISSED.to_string());
        }

        let status = host_command("pkexec")
            .arg(&script)
            .status()
            .map_err(|err| format!("could not reach the host ({err})"))?;

        forget_host_helper();

        if status.success() {
            clear_backoff();
            return Ok(());
        }
        Err(match status.code() {
            // Recorded, so that changes waiting behind this one don't ask again.
            Some(PKEXEC_DISMISSED) => {
                note_auth_refusal();
                PROMPT_DISMISSED.to_string()
            }
            Some(PKEXEC_NOT_AUTHORIZED) => {
                note_auth_refusal();
                "authentication failed, or the setup could not be run on the host".to_string()
            }
            _ => format!("the setup exited with {status}"),
        })
    })
}

/// Set when the setup ran but couldn't install anything, for example because
/// `/usr/local` is read-only. Running it again would only ask for a password.
pub(super) static SETUP_INEFFECTIVE: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
mod tests {
    use super::*;

    /// Debian-based systems don't let us look in `/etc/polkit-1/rules.d`.
    #[test]
    fn a_rule_we_cannot_see_is_not_a_rule_that_is_missing() {
        for path in RULE_CANDIDATES {
            let dir = path.rsplit_once('/').unwrap().0;
            let installed = |flag: &str, asked: &str| (flag, asked) == ("-f", *path);
            let closed_dir = |flag: &str, asked: &str| (flag, asked) == ("-d", dir);
            let open_dir = |flag: &str, asked: &str| flag != "-f" && asked == dir;
            let no_dir = |_: &str, _: &str| false;

            assert!(may_have_rule(path, installed));
            assert!(may_have_rule(path, closed_dir));
            assert!(!may_have_rule(path, open_dir));
            assert!(!may_have_rule(path, no_dir));
        }
    }

    #[test]
    fn an_outdated_helper_gives_way_to_a_current_one() {
        let current = nightlight_core::HELPER_CONTRACT;
        let picked = pick_installed_helper([(USR_BIN, None), (USR_LOCAL_BIN, Some(current))]);
        assert!(matches!(picked, Some(HostHelper::Whitelisted(path)) if path == USR_LOCAL_BIN));

        let picked =
            pick_installed_helper([(USR_BIN, Some(current - 1)), (USR_LOCAL_BIN, Some(current))]);
        assert!(matches!(picked, Some(HostHelper::Whitelisted(path)) if path == USR_LOCAL_BIN));
    }

    #[test]
    fn the_first_current_helper_wins() {
        let current = nightlight_core::HELPER_CONTRACT;
        let picked =
            pick_installed_helper([(USR_BIN, Some(current)), (USR_LOCAL_BIN, Some(current + 1))]);
        assert!(matches!(picked, Some(HostHelper::Whitelisted(path)) if path == USR_BIN));
    }

    #[test]
    fn only_outdated_helpers_name_the_first() {
        let picked = pick_installed_helper([(USR_BIN, None), (USR_LOCAL_BIN, None)]);
        assert!(matches!(picked, Some(HostHelper::Outdated(path)) if path == USR_BIN));
        assert!(pick_installed_helper([]).is_none());
    }

    const USR_BIN: &str = HELPER_CANDIDATES[0];
    const USR_LOCAL_BIN: &str = HELPER_CANDIDATES[1];

    #[test]
    fn only_sudo_and_wheel_skip_the_password() {
        assert!(lists_a_passwordless_group(
            "daniel adm cdrom sudo dip plugdev"
        ));
        assert!(lists_a_passwordless_group("alex wheel\n"));
        assert!(!lists_a_passwordless_group("guest users"));
        // Whole names only.
        assert!(!lists_a_passwordless_group("sudoers wheelers"));
        assert!(!lists_a_passwordless_group(""));
    }
}
