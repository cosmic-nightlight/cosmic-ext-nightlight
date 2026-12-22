// SPDX-License-Identifier: MPL-2.0

//! Running the privileged helper through `pkexec`.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::config;

use super::host::{bundled_host_path, host_has_executable, in_flatpak};
use super::lock::with_apply_lock;
use super::record::TintState;
use super::setup::{
    forget_host_helper, host_helper_path, host_setup, setup_is_ineffective, would_prompt,
    HostSetup, HELPER_CANDIDATES, SETUP_INEFFECTIVE,
};

/// Resolves the helper path: the first candidate that exists is used, falling
/// back to the `.deb`'s path so pkexec produces a clear error naming it.
///
/// Unsandboxed this re-checks every call, which is a cheap local `stat`, so an
/// install or removal is picked up without restarting. Sandboxed the same
/// question costs a round trip out of the sandbox — see [`host_helper_path`].
///
/// The `COSMIC_EXT_NIGHTLIGHT_HELPER` override is handled a level up, in
/// [`privileged_program`], so that it wins over the setup routing too.
fn helper_path() -> String {
    if in_flatpak() {
        return host_helper_path();
    }
    for candidate in HELPER_CANDIDATES {
        if std::path::Path::new(candidate).exists() {
            return candidate.to_string();
        }
    }
    if let Some(beside) = libexec_helper_path().filter(|path| path.exists()) {
        return beside.to_string_lossy().into_owned();
    }
    HELPER_CANDIDATES[0].to_string()
}

/// The helper in the `libexec` directory beside our own `bin`, for a package
/// that installs to a prefix of its own instead of `/usr`.
///
/// This is the Nix package: NixOS has no `/usr/bin`, and the helper lives in the
/// same store path as we do. Its NixOS module writes a polkit rule naming that
/// exact path, so it runs without a password like the fixed paths do. It comes
/// after them so a development build run from `target/` still uses an installed
/// helper rather than its own copy, which no rule names.
fn libexec_helper_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    libexec_helper_beside(&exe)
}

/// The path [`libexec_helper_path`] looks at for a given binary. Split out so it
/// can be tested without depending on where the test binary lives.
fn libexec_helper_beside(exe: &std::path::Path) -> Option<PathBuf> {
    let prefix = exe.parent()?.parent()?;
    Some(prefix.join("libexec").join("cosmic-ext-nightlight-helper"))
}

/// The graphical-session VT, as the `--session-vt` argument to the helper, or
/// an empty vec if `XDG_VTNR` is unset (no local VT — best-effort, the helper
/// then snapshots the foreground VT). `pkexec` strips the environment, so this
/// has to be passed explicitly rather than inherited.
///
/// Flatpak passes `XDG_VTNR` into the sandbox, so this works there too — which
/// matters, because the host side of `flatpak-spawn --host` does *not* inherit
/// it and could not work the VT out for itself.
fn session_vt_args() -> Vec<String> {
    match std::env::var("XDG_VTNR") {
        Ok(vt) if !vt.is_empty() => vec!["--session-vt".to_string(), vt],
        _ => Vec::new(),
    }
}

/// What the privileged call should run, and whether that program also installs.
///
/// Sandboxed and not yet set up, this is the setup program rather than the helper
/// — it installs, then forwards the same arguments on to what it installed. The
/// user was going to be asked for a password by this call either way, so spending
/// that one prompt on both the change and the setup is strictly better than
/// spending it on the change alone and asking again next time.
///
/// A stale contract routes here too: an old helper would reject arguments it does
/// not know and the apply would simply fail, so replacing it is the only way the
/// change lands. That does cost a prompt on a system that had been silent, which
/// is the intended price of a contract bump — see `HELPER_CONTRACT`.
fn privileged_program() -> (String, bool) {
    // An override names the program outright, so honor it ahead of the setup
    // routing rather than installing something else over the top of it.
    if let Ok(path) = std::env::var("COSMIC_EXT_NIGHTLIGHT_HELPER") {
        return (path, false);
    }
    if in_flatpak() && host_setup() != HostSetup::Ready && !setup_is_ineffective() {
        if let Some(setup) = bundled_host_path("cosmic-ext-nightlight-setup") {
            return (setup, true);
        }
    }
    (helper_path(), false)
}

/// Why an apply didn't happen, which decides how hard to back off from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    /// pkexec refused: the prompt was dismissed, or polkit did not authorize the
    /// user at all. Either way this is a person saying no — or a machine on which
    /// the answer will keep being no — rather than a transient fault, so retrying
    /// on the usual timescale would only re-open the dialog they just closed.
    /// See `FIRST_AUTH_RETRY_DELAY`.
    Auth,
    /// Anything else. Chiefly the helper's own non-zero exit (a display asleep,
    /// no CRTCs up yet, the session not foreground), and a helper that has gone
    /// missing underneath us. All worth retrying soon — the world may change.
    Other,
    /// Some displays took the change and some didn't
    /// ([`nightlight_core::EXIT_PARTIAL`]). Retried on the same scale as
    /// [`Failure::Other`], but only a few times; see `settle_failure`.
    Partial,
}

/// pkexec's exit code for "the user dismissed the authentication dialog".
pub(super) const PKEXEC_DISMISSED: i32 = 126;

/// pkexec's exit code for "not authorized, authentication failed, or an error
/// occurred" — which lumps polkit turning the user down together with pkexec
/// being unable to run the program at all. [`run_helper`] tells those apart by
/// looking to see whether the program is still there.
///
/// Neither code can come from our own programs: the helper exits 0 or 1, and so
/// does the setup script. Nor can they be a shell's own "found but not
/// executable", since pkexec is always invoked directly rather than through one.
pub(super) const PKEXEC_NOT_AUTHORIZED: i32 = 127;

/// Whether the program we just asked pkexec to run is actually there. Answered
/// only on a failure path, to resolve what exit 127 meant.
fn program_exists(program: &str) -> bool {
    if in_flatpak() {
        host_has_executable(program)
    } else {
        std::path::Path::new(program).exists()
    }
}

/// Runs the helper via `pkexec` with the given arguments, logging the result.
/// `Ok` only if it ran and exited successfully, so callers (the daemon) can
/// retry instead of assuming a failed apply took effect.
///
/// Sandboxed, the whole thing is prefixed with `flatpak-spawn --host` so that
/// pkexec and the helper both run on the host rather than in here. `flatpak-spawn`
/// passes the child's exit code through unchanged, so pkexec's own codes are
/// readable from in here.
fn run_helper(args: &[String]) -> Result<(), Failure> {
    let (program, installs) = privileged_program();
    let mut command = pkexec_command();
    command
        .arg(&program)
        .args(args)
        .args(session_vt_args())
        .stdout(Stdio::piped());

    let result = command.spawn().and_then(|child| child.wait_with_output());
    if let Ok(output) = &result {
        let stdout = String::from_utf8_lossy(&output.stdout);
        // Passed on, so the log reads as it did when the helper wrote to it.
        print!("{stdout}");
        note_route(nightlight_core::parse_route(&stdout));
    }

    match result.map(|output| output.status) {
        Ok(status) if status.success() => {
            println!("backend: helper applied {args:?}");
            if installs {
                // The host just changed under us: there should now be a
                // whitelisted helper, so re-resolve and stop routing through the
                // setup.
                forget_host_helper();
                // Unless there isn't. The setup installs best-effort and forwards
                // the change either way, so a host it cannot write to lands here
                // looking like a success. Notice that now, or every later apply
                // would route through it again and charge a password prompt for
                // an install that cannot happen.
                if host_setup() != HostSetup::Ready {
                    eprintln!(
                        "backend: the setup ran but installed nothing; falling back to the bundled helper"
                    );
                    SETUP_INEFFECTIVE.store(true, Ordering::Relaxed);
                }
            }
            Ok(())
        }
        Ok(status) => {
            // A missing helper arrives here rather than in the `Err` arm: pkexec
            // launched fine and it is pkexec that reports the program is gone.
            eprintln!("backend: helper exited with {status} (args: {args:?})");
            forget_host_helper();
            Err(match status.code() {
                // The dialog was closed. A person said no.
                Some(PKEXEC_DISMISSED) => Failure::Auth,
                // Only the helper itself says this. Through the setup script it
                // could also be the script failing, so it means nothing there.
                Some(code) if !installs && code == i32::from(nightlight_core::EXIT_PARTIAL) => {
                    Failure::Partial
                }
                // Overloaded, so look: a program still sitting where we left it
                // means polkit turned us down, which asking again shortly will
                // not change. One that has gone means it was swapped underneath
                // us — a `.deb` upgrade mid-flight — and is worth retrying soon.
                Some(PKEXEC_NOT_AUTHORIZED) if program_exists(&program) => Failure::Auth,
                _ => Failure::Other,
            })
        }
        Err(err) => {
            let launcher = if in_flatpak() {
                "flatpak-spawn"
            } else {
                "pkexec"
            };
            eprintln!("backend: failed to launch {launcher} for {program} ({err})");
            forget_host_helper();
            Err(Failure::Other)
        }
    }
}

/// Remembers whether changes on this machine need the VT bounce, so the GUIs
/// can say the screen may flicker.
///
/// A change that was already showing tried neither route, and a helper too old
/// to say leaves the route unknown. Neither tells us anything, so both keep
/// whatever was learned before.
fn note_route(route: Option<nightlight_core::Route>) {
    use nightlight_core::Route;
    match route {
        Some(Route::Bounced) => config::store_flickers(true),
        Some(Route::Borrowed) => config::store_flickers(false),
        Some(Route::Unchanged) | None => {}
    }
}

/// `pkexec`, reached through `flatpak-spawn --host` when sandboxed.
fn pkexec_command() -> Command {
    if in_flatpak() {
        let mut command = Command::new("flatpak-spawn");
        command.args(["--host", "pkexec"]);
        command
    } else {
        Command::new("pkexec")
    }
}

/// How long a change takes to fade in. Long enough to read as a fade and not a
/// jump, short enough that a toggle still feels like it answered the click.
const FADE: Duration = Duration::from_millis(1000);

/// How long each step of a slider drag takes to fade in. The slider moves in
/// steps, and this is what makes the screen glide between them.
const PREVIEW_FADE: Duration = Duration::from_millis(120);

/// The helper arguments that put `state` on the screen.
fn tint_args(state: TintState, brightness: f32, fade: Duration) -> Vec<String> {
    let mut args = match state {
        Some(kelvin) => vec![
            "--temp".to_string(),
            kelvin.to_string(),
            "--brightness".to_string(),
            format!("{brightness:.3}"),
        ],
        None => vec!["--off".to_string()],
    };
    args.extend(["--fade-ms".to_string(), fade.as_millis().to_string()]);
    args
}

/// Pushes `state` to every display through the helper. Callers must already
/// hold the apply lock; use `apply_now` or `reconcile` instead.
pub(super) fn apply_unlocked(state: TintState, brightness: f32) -> Result<(), Failure> {
    run_helper(&tint_args(state, brightness, FADE))
}

/// How long to leave previews alone after one did not work.
///
/// A preview only runs where the screen can change without a blink. Where it
/// can't, the helper says so and changes nothing, and asking again on every
/// step of the drag would spawn it for nothing. Not forever, though: the same
/// answer comes back for passing reasons too, like the session being in the
/// background.
const PREVIEW_PAUSE: Duration = Duration::from_secs(30);

/// When the last preview failed, if one has.
fn preview_failed_at() -> &'static Mutex<Option<Instant>> {
    static FAILED: Mutex<Option<Instant>> = Mutex::new(None);
    &FAILED
}

/// Shows `kelvin` at `brightness` on the screen without recording it, while a
/// slider is still being dragged.
///
/// It must never cost the user anything: no password prompt, no setup, no
/// blink. So it only runs when the helper is reachable without a prompt, and it
/// asks the helper for a live change, which the helper refuses where it would
/// need a VT bounce. The drag then previews nothing and the change lands on
/// release, as it always did.
///
/// The shared record is left alone on purpose. It keeps describing the stored
/// setting, so our other processes go on seeing nothing to do while the drag
/// lasts. The release applies for real and records what ended up on screen.
pub(super) fn preview_now(kelvin: u32, brightness: f32) {
    let paused = preview_failed_at()
        .lock()
        .is_ok_and(|failed| failed.is_some_and(|at| at.elapsed() < PREVIEW_PAUSE));
    if paused || would_prompt() {
        return;
    }
    let (program, installs) = privileged_program();
    if installs {
        return;
    }
    let mut command = pkexec_command();
    command
        .arg(&program)
        .args(tint_args(Some(kelvin), brightness, PREVIEW_FADE))
        .arg("--live")
        .args(session_vt_args())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let shown = with_apply_lock(|| command.status().is_ok_and(|status| status.success()));
    if !shown {
        if let Ok(mut failed) = preview_failed_at().lock() {
            *failed = Some(Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_change_asks_for_a_fade() {
        let on = tint_args(Some(3500), 0.9, FADE);
        assert_eq!(
            on,
            [
                "--temp",
                "3500",
                "--brightness",
                "0.900",
                "--fade-ms",
                "1000"
            ]
        );
        assert_eq!(tint_args(None, 0.9, FADE), ["--off", "--fade-ms", "1000"]);
    }

    /// A Nix store path keeps the helper in `libexec` beside the app's `bin`.
    #[test]
    fn the_libexec_helper_sits_beside_our_own_bin() {
        assert_eq!(
            libexec_helper_beside(std::path::Path::new(
                "/nix/store/abc-cosmic-ext-nightlight-0.6.0/bin/.cosmic-ext-nightlight-wrapped"
            )),
            Some(PathBuf::from(
                "/nix/store/abc-cosmic-ext-nightlight-0.6.0/libexec/cosmic-ext-nightlight-helper"
            ))
        );
    }
}
