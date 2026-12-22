// SPDX-License-Identifier: MPL-2.0

//! Finding the helper on the host, and the one-time setup that installs it.

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use super::backoff::{clear_backoff, note_auth_refusal, refused_since};
use super::helper::{PKEXEC_DISMISSED, PKEXEC_NOT_AUTHORIZED};
use super::host::{
    bundled_host_path, host_can_search, host_command, host_has_dir, host_has_executable,
    host_has_file, in_flatpak,
};
use super::lock::with_apply_lock;
use super::old_flatpak::retire_old_flatpak;

/// Where the helper may live on the host, in priority order. The `.deb` installs
/// to `/usr/bin`; `install.sh` and the flatpak's host setup use `/usr/local/bin`.
/// Both paths are whitelisted by the polkit rule, so either can run without a
/// password — which is why they are tried ahead of the flatpak's own bundled copy
/// (see [`bundled_helper_path`]), which is not.
///
/// Sandboxed, a path only wins if its helper speaks our contract. See
/// [`pick_installed_helper`] for why order alone is not enough.
pub(super) const HELPER_CANDIDATES: &[&str] = &[
    "/usr/bin/cosmic-ext-nightlight-helper",
    "/usr/local/bin/cosmic-ext-nightlight-helper",
];

/// Where the polkit rule may live on the host. `install.sh` and the flatpak's
/// host setup both write the first; the second is where a distro package would
/// put it. Either one authorizes every path in [`HELPER_CANDIDATES`].
const RULE_CANDIDATES: &[&str] = &[
    "/etc/polkit-1/rules.d/49-cosmic-ext-nightlight.rules",
    "/usr/share/polkit-1/rules.d/49-cosmic-ext-nightlight.rules",
];

/// The path the flatpak's host setup installs to, and so the one to name in an
/// error when nothing is found at all.
const SETUP_INSTALLS_TO: &str = HELPER_CANDIDATES[1];

/// What looking for one polkit rule turned up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuleProbe {
    /// The rule is there.
    Present,
    /// It is not: the directory that would hold it is open to us, and does not.
    Absent,
    /// No answer. That directory cannot be searched from here, so a rule sitting
    /// in it looks exactly like one that was never installed.
    Unreadable,
}

/// Looks for one polkit rule on the host, keeping "not there" apart from
/// "cannot look".
///
/// `test -f` needs search permission on every directory along the way and
/// answers false when it is missing either the file or the permission — two
/// results that mean opposite things to a caller, which is why they cannot be
/// left folded together here.
fn probe_rule(path: &str) -> RuleProbe {
    if host_has_file(path) {
        return RuleProbe::Present;
    }
    let Some(dir) = std::path::Path::new(path)
        .parent()
        .and_then(std::path::Path::to_str)
    else {
        return RuleProbe::Absent;
    };
    // A directory that is there but closed to us is the case this exists for. One
    // that is not there at all holds no rule and is a genuine `Absent`; `test -x`
    // alone cannot tell those apart, since both come back false.
    if host_has_dir(dir) && !host_can_search(dir) {
        return RuleProbe::Unreadable;
    }
    RuleProbe::Absent
}

/// Whether the host carries the rule that makes the whitelisted helper paths
/// password-less. Without it those paths are just ordinary programs, and pkexec
/// prompts for every apply.
///
/// A rule we cannot see counts as installed. That is not optimism, it is the only
/// safe way round. Polkit's own `/etc/polkit-1/rules.d` — where both the setup and
/// `install.sh` write — is `0750 root:polkitd` across the Debian family, so the
/// probe cannot see a rule sitting in it on very nearly every host this build runs
/// on. And being wrong in that direction is far the more expensive of the two:
/// [`HostSetup::Needed`] is what routes an apply through the setup program, whose
/// path inside the flatpak no rule whitelists, so a false `Needed` *causes* a
/// password prompt on every single change — the exact thing a missing rule was
/// being looked for in order to prevent. A false `Ready` costs only a setup offer
/// withheld from a host that was going to keep prompting either way.
fn host_has_polkit_rule() -> bool {
    RULE_CANDIDATES
        .iter()
        .map(|path| probe_rule(path))
        .any(counts_as_installed)
}

/// Whether one candidate's probe counts as the rule being installed. See
/// [`host_has_polkit_rule`] for why "cannot look" lands on the yes side.
fn counts_as_installed(probe: RuleProbe) -> bool {
    probe != RuleProbe::Absent
}

/// The helper we ship inside the flatpak, as the host sees it.
fn bundled_helper_path() -> Option<String> {
    bundled_host_path("cosmic-ext-nightlight-helper")
}

/// What probing the host turned up — which decides whether the answer is worth
/// remembering. See [`host_helper_path`].
enum HostHelper {
    /// A polkit-whitelisted path. Applies cost no password, and nothing the user
    /// can do later improves on that, so this answer is final.
    Whitelisted(String),
    /// A polkit-whitelisted path whose helper is too old for our command line,
    /// with no current one at any other whitelisted path. Running the host setup
    /// installs a current one, so this answer can go out of date too.
    Outdated(String),
    /// Our own bundled copy. It works, but no rule names its path, so pkexec
    /// prompts every time — and running the host setup replaces it with a
    /// whitelisted path. This answer can therefore go out of date.
    Bundled(String),
    /// Nothing anywhere: no host install, and our own copy unreachable.
    Missing,
}

/// Probes the host for a helper, in preference order, because our own `/usr` is
/// the flatpak runtime rather than the host's.
///
/// The whitelisted paths come first so a set-up system never falls back. Our
/// bundled copy is the last resort and is deliberately still *usable*: the app
/// tints the screen before the host setup has ever been run rather than failing
/// outright. The setup stops the prompting; it does not unlock the feature.
///
/// Costs one or two `flatpak-spawn`s per candidate (a stat, then `--version` for
/// one that is there). See [`host_helper_path`] for when that is paid.
fn probe_host_helper() -> HostHelper {
    let installed = HELPER_CANDIDATES
        .iter()
        .filter(|candidate| host_has_executable(candidate))
        .map(|candidate| (*candidate, host_helper_contract(candidate)));
    if let Some(found) = pick_installed_helper(installed) {
        return found;
    }
    if let Some(bundled) = bundled_helper_path() {
        if host_has_executable(&bundled) {
            return HostHelper::Bundled(bundled);
        }
    }
    HostHelper::Missing
}

/// Picks from the whitelisted helpers found on the host, given in
/// [`HELPER_CANDIDATES`] order with the contract each one reported: the first
/// that speaks ours, or else the first one found, as [`HostHelper::Outdated`].
///
/// Taking the first one found regardless trapped anyone with an old `.deb` still
/// installed. Its `/usr/bin` helper read as outdated, so every apply went through
/// the setup, which installs to `/usr/local/bin` and so could never fix it. That
/// was a password prompt on every change, and a contract bump would have done
/// the same to every `.deb` user running the flatpak alongside.
///
/// Lazy over `found`, so a current helper at the first path costs no
/// `--version` for the second.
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

/// The helper resolved for a sandboxed apply, once that answer is worth keeping.
/// Empty outside a flatpak, where resolution is a cheap local `stat`.
static HOST_HELPER: Mutex<Option<String>> = Mutex::new(None);

/// The helper to run for a sandboxed apply, remembering the answer only once it
/// is final.
///
/// A [`HostHelper::Whitelisted`] result cannot be improved on, so it is kept and
/// the probes are paid once. Anything else is re-probed on every apply, which is
/// what makes the host setup take effect *without restarting the app*: the setup
/// is offered from inside the running app, so an answer cached before it ran
/// would otherwise keep prompting for a password afterwards and read as a setup
/// that silently failed.
///
/// The cost is bounded and lands in the right place — two `flatpak-spawn`s per
/// apply, paid only while degraded, where a password prompt already dwarfs them.
pub(super) fn host_helper_path() -> String {
    if let Some(path) = HOST_HELPER.lock().ok().and_then(|held| held.clone()) {
        return path;
    }
    match probe_host_helper() {
        HostHelper::Whitelisted(path) => {
            if let Ok(mut held) = HOST_HELPER.lock() {
                *held = Some(path.clone());
            }
            path
        }
        HostHelper::Outdated(path) | HostHelper::Bundled(path) => path,
        // Name the path the setup installs to, so pkexec's error points at what
        // is missing rather than at a sandbox-internal path meaningless outside.
        HostHelper::Missing => SETUP_INSTALLS_TO.to_string(),
    }
}

/// Drops everything remembered about the host, so the next question resolves
/// from scratch.
///
/// Called whenever an apply fails, because the cheap explanation for a helper
/// that worked and then didn't is that it is no longer there — a `.deb` upgrade
/// swapping it out mid-flight, or an uninstall. Without this, the one answer we
/// treat as final could wedge a long-running instance until it was restarted.
///
/// Most failures are something else entirely (a dismissed password prompt,
/// displays asleep, the session not foreground), and for those this is merely one
/// re-probe on the next attempt — already damped by the retry backoff.
pub(super) fn forget_host_helper() {
    if let Ok(mut held) = HOST_HELPER.lock() {
        *held = None;
    }
    HOST_SETUP_READY.store(false, Ordering::Relaxed);
}

/// What the GUI should offer the user about the host-side helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostSetup {
    /// Nothing to offer. Not sandboxed at all, or a host helper is installed and
    /// still speaks our contract.
    Ready,
    /// Sandboxed without a working host install: no helper at a whitelisted path,
    /// or one with no polkit rule to make it password-less. Everything works, but
    /// a change has to ask for the one-time permission before it lands, and asks
    /// again on the next change until it is granted.
    Needed,
    /// A host helper is installed, but it predates the command line this build
    /// sends it. Installed once by an older release and never refreshed since.
    Outdated,
}

/// Set once the host has been found fully set up. That is the one answer worth
/// remembering, for the same reason [`host_helper_path`] only remembers a
/// whitelisted path: nothing the user can do improves on it, while re-deriving it
/// costs round trips out of the sandbox.
static HOST_SETUP_READY: AtomicBool = AtomicBool::new(false);

/// Whether to offer the user the one-time host setup, and which way to word it.
///
/// Every answer but [`HostSetup::Ready`] is re-probed rather than held, because
/// those are precisely the answers something else may have just made stale — our
/// own other processes above all. The setup is offered from the settings window,
/// but the applet and the daemon steer their applies by the same verdict and each
/// works it out separately. Holding a `Needed` there left the applet sending
/// applies through the setup program long after the settings window had finished
/// the setup, and the setup program's path is inside the flatpak, which no rule
/// whitelists — so it charged the user a second password prompt for the privilege
/// of re-installing what was already installed.
///
/// The re-probe is a handful of `flatpak-spawn`s, paid once a tick and only while the app
/// is unconfigured — which is exactly the state in which every one of those ticks
/// is otherwise liable for a password prompt.
pub fn host_setup() -> HostSetup {
    if HOST_SETUP_READY.load(Ordering::Relaxed) {
        return HostSetup::Ready;
    }
    let state = probe_host_setup();
    if state == HostSetup::Ready {
        HOST_SETUP_READY.store(true, Ordering::Relaxed);
        // The setup that just finished is what takes the old flatpak's uninstall
        // cleanup off the host, and that is what this was waiting for.
        retire_old_flatpak();
    }
    state
}

fn probe_host_setup() -> HostSetup {
    // The `.deb` ships the GUI and the helper in one package, so they cannot
    // disagree and there is nothing to install.
    if !in_flatpak() {
        return HostSetup::Ready;
    }
    match probe_host_helper() {
        // A helper at a whitelisted path is only half the setup: the rule is what
        // makes that path password-less, and without it every apply still prompts
        // — the exact thing the setup exists to stop. Checking the helper alone
        // called such a host `Ready`, which is also what stops
        // `privileged_program` routing through the setup, so the missing half
        // never got installed and the prompting had no end.
        //
        // Half-installed is reachable in ordinary use: the setup writes the two
        // separately and is deliberately non-fatal when only the second fails, and
        // an uninstall can take away either one.
        HostHelper::Whitelisted(_) if host_has_polkit_rule() => HostSetup::Ready,
        // Either too old to understand us, or old enough to predate `--version`
        // entirely. Same remedy, so the same answer.
        HostHelper::Outdated(_) if host_has_polkit_rule() => HostSetup::Outdated,
        HostHelper::Whitelisted(_)
        | HostHelper::Outdated(_)
        | HostHelper::Bundled(_)
        | HostHelper::Missing => HostSetup::Needed,
    }
}

/// Whether a privileged call would put a password prompt on the screen right
/// now.
///
/// [`HostSetup::Ready`] is exactly the state in which it would not: a helper
/// sitting at a path the polkit rule whitelists, speaking a command line this
/// build still knows. Every other answer routes the call through the setup
/// program instead — see `privileged_program` — whose path inside the flatpak
/// no rule can name, so it asks. Unsandboxed there is nothing to install and the
/// answer is always `Ready`.
///
/// Neither install helps a user the rule does not cover, though. It only lets
/// members of `sudo` and `wheel` through, so for anyone else every call asks,
/// and for an account that isn't an administrator it asks for a password that
/// account doesn't have.
pub(super) fn would_prompt() -> bool {
    host_setup() != HostSetup::Ready || !in_passwordless_group()
}

/// The groups `polkit/49-cosmic-ext-nightlight.rules` lets run the helper without a
/// password. Keep the two in step.
const PASSWORDLESS_GROUPS: [&str; 2] = ["sudo", "wheel"];

/// Whether the user is in one of [`PASSWORDLESS_GROUPS`].
///
/// Asked of the host, because a flatpak's own group list can't name the host's
/// groups. Asked by user name, because polkit checks the group database rather
/// than the groups this session started with, so someone just added to `sudo`
/// counts straight away. Learned once per process.
///
/// Answers yes when `id` can't tell us, which is how this behaved before it
/// asked: the cost of being wrong that way is the prompt it always had.
fn in_passwordless_group() -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    *ANSWER.get_or_init(|| {
        let mut command = host_command("id", None);
        command.arg("-Gn");
        if let Ok(user) = std::env::var("USER") {
            command.arg("--").arg(user);
        }
        let output = match command.stderr(Stdio::null()).output() {
            Ok(output) if output.status.success() => output,
            _ => return true,
        };
        let member = lists_a_passwordless_group(&String::from_utf8_lossy(&output.stdout));
        if !member {
            println!(
                "backend: not in sudo or wheel, so changes nobody asked for will wait rather than ask for a password"
            );
        }
        member
    })
}

/// Whether `id -Gn` output names one of [`PASSWORDLESS_GROUPS`].
fn lists_a_passwordless_group(groups: &str) -> bool {
    groups
        .split_whitespace()
        .any(|group| PASSWORDLESS_GROUPS.contains(&group))
}

/// Asks the installed helper which command line it speaks. Needs no privilege,
/// so no pkexec and no prompt.
fn host_helper_contract(path: &str) -> Option<u32> {
    let output = Command::new("flatpak-spawn")
        .args(["--host", path, "--version"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    nightlight_core::parse_contract(&String::from_utf8_lossy(&output.stdout))
}

/// What the settings row says when the setup never got as far as asking, because
/// the user had already turned down a prompt it would only have repeated.
/// Worded as what happened from where they were sitting: they dismissed the
/// dialog that would have authorized this.
const PROMPT_DISMISSED: &str = "the password prompt was dismissed";

/// Runs the one-time host setup: copies our bundled helper to a root-owned path
/// and installs the polkit rule beside it. Costs exactly one password prompt,
/// after which applies stop prompting.
///
/// Takes the apply lock, so its prompt cannot land on top of one an apply is
/// already showing. Without that the two ran on different threads with nothing
/// between them, and picking a schedule while a toggle's prompt was still up put
/// a second dialog on the screen beside the first.
///
/// **Blocks** on the lock and on the prompt, so callers must keep it off the UI
/// thread.
pub fn run_host_setup() -> Result<(), String> {
    if !in_flatpak() {
        return Err("the host setup applies to the flatpak build only".to_string());
    }
    // Sampled before the wait for the lock, because it is the moment the *user*
    // asked that decides whether a refusal arriving in the meantime answers this
    // request too.
    let requested_at = SystemTime::now();
    let script = bundled_host_path("cosmic-ext-nightlight-setup")
        .ok_or("could not find the setup program inside the flatpak")?;

    with_apply_lock(|| {
        // Whoever held the lock may have been turned down while we waited. The
        // setup asks for the very same credential, so putting it up now would be
        // re-asking a question just answered — which from the user's side is the
        // dialog they cancelled coming straight back.
        if refused_since(requested_at) {
            return Err(PROMPT_DISMISSED.to_string());
        }

        let status = Command::new("flatpak-spawn")
            .args(["--host", "pkexec", &script])
            .status()
            .map_err(|err| format!("could not reach the host ({err})"))?;

        // Whether or not it succeeded, what is installed may have moved.
        forget_host_helper();

        if status.success() {
            clear_backoff();
            return Ok(());
        }
        Err(match status.code() {
            // pkexec's own codes, distinct from anything the script returns (it
            // exits 0 or 1). See `PKEXEC_DISMISSED` for what each one covers.
            //
            // Both are the user declining, and recording that is what stops the
            // applies queued behind us from spending the same refusal again.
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

/// Set once the setup has run to completion and left the host no better off,
/// which means it cannot install here — `/usr/local` or `/etc` read-only, or
/// otherwise locked down.
///
/// Without this the app would route every later apply through the setup as well,
/// re-running an install that cannot work and charging a password prompt for it
/// on every schedule transition, forever. Falling back to the bundled helper
/// still prompts — there is no avoiding that with no host helper to reach — but
/// it stops promising an install that is never going to happen.
pub(super) static SETUP_INEFFECTIVE: AtomicBool = AtomicBool::new(false);

pub(super) fn setup_is_ineffective() -> bool {
    SETUP_INEFFECTIVE.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The regression this exists for. `/etc/polkit-1/rules.d` is `0750
    /// root:polkitd` across the Debian family, so the rule the setup installs
    /// there is invisible to the user we run as, and reading that as "not
    /// installed" pinned the app at `Needed` forever: the setup row never went
    /// away, a schedule picked in the settings window was reverted the instant
    /// its setup "failed", and every apply was routed through the setup program —
    /// which no rule whitelists — so the prompting the rule exists to stop
    /// happened on every change, in the applet as well as the window.
    #[test]
    fn a_rule_we_cannot_see_is_not_a_rule_that_is_missing() {
        assert!(counts_as_installed(RuleProbe::Present));
        assert!(counts_as_installed(RuleProbe::Unreadable));
        assert!(!counts_as_installed(RuleProbe::Absent));
    }

    /// An old `.deb` at `/usr/bin` must not hide a current helper at
    /// `/usr/local/bin`. Picking it anyway sent every apply through a setup that
    /// could not fix it, at a password prompt each time.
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

    /// Each rule candidate has to have a parent directory for [`probe_rule`] to
    /// ask about, or it could never report anything but `Absent` and the case
    /// above would be unreachable.
    #[test]
    fn every_rule_candidate_has_a_directory_to_probe() {
        for path in RULE_CANDIDATES {
            assert!(
                std::path::Path::new(path)
                    .parent()
                    .and_then(std::path::Path::to_str)
                    .is_some(),
                "{path} has no parent directory"
            );
        }
    }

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
