// SPDX-License-Identifier: MPL-2.0

//! Running the privileged helper through `pkexec`.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::config;

use super::host::{bundled_host_path, host_command, host_test, in_flatpak};
use super::lock::{locked, with_apply_lock};
use super::record::TintState;
use super::setup::{
    forget_host_helper, host_helper_path, host_setup, would_prompt, HostSetup, HELPER_CANDIDATES,
    SETUP_INEFFECTIVE,
};

/// The helper to run. If none is found this names the `.deb`'s path, so that
/// pkexec's error says what is missing.
fn helper_path() -> String {
    if in_flatpak() {
        return host_helper_path();
    }
    for candidate in HELPER_CANDIDATES {
        if std::path::Path::new(candidate).exists() {
            return candidate.to_string();
        }
    }
    let beside_us = std::env::current_exe()
        .ok()
        .and_then(|exe| libexec_helper_beside(&exe));
    if let Some(helper) = beside_us.filter(|path| path.exists()) {
        return helper.to_string_lossy().into_owned();
    }
    HELPER_CANDIDATES[0].to_string()
}

/// The helper in `libexec` next to our `bin`, which is where the Nix package
/// puts it.
fn libexec_helper_beside(exe: &std::path::Path) -> Option<PathBuf> {
    let prefix = exe.parent()?.parent()?;
    Some(prefix.join("libexec").join("cosmic-ext-nightlight-helper"))
}

/// Tells the helper which VT our session is on. pkexec clears the environment,
/// so it can't find out for itself.
fn session_vt_args() -> Vec<String> {
    match std::env::var("XDG_VTNR") {
        Ok(vt) if !vt.is_empty() => vec!["--session-vt".to_string(), vt],
        _ => Vec::new(),
    }
}

/// The program to run, and whether it is the setup.
///
/// A flatpak that isn't set up would show a password prompt here anyway, so it
/// runs the setup, which installs the helper and then makes the change.
fn privileged_program() -> (String, bool) {
    if let Ok(path) = std::env::var("COSMIC_EXT_NIGHTLIGHT_HELPER") {
        return (path, false);
    }
    if in_flatpak()
        && host_setup() != HostSetup::Ready
        && !SETUP_INEFFECTIVE.load(Ordering::Relaxed)
    {
        if let Some(setup) = bundled_host_path("cosmic-ext-nightlight-setup") {
            return (setup, true);
        }
    }
    (helper_path(), false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    /// The prompt was dismissed, or polkit said no. Asking again soon won't help.
    Auth,
    /// Anything else, like a display that is asleep. Worth retrying soon.
    Other,
    /// Some displays changed and some didn't. Retried only a few times.
    Partial,
}

/// pkexec's exit code when the prompt is dismissed.
pub(super) const PKEXEC_DISMISSED: i32 = 126;

/// pkexec's exit code both for "not authorized" and for a program it couldn't
/// run. [`run_helper`] tells them apart.
pub(super) const PKEXEC_NOT_AUTHORIZED: i32 = 127;

fn program_exists(program: &str) -> bool {
    if in_flatpak() {
        host_test("-x", program)
    } else {
        std::path::Path::new(program).exists()
    }
}

/// Runs the helper through pkexec with `args`. `flatpak-spawn` passes on the exit
/// code, so this reads the same in the sandbox.
fn run_helper(args: &[String]) -> Result<(), Failure> {
    let (program, installs) = privileged_program();
    let mut command = host_command("pkexec");
    command
        .arg(&program)
        .args(args)
        .args(session_vt_args())
        .stdout(Stdio::piped());

    let result = command.spawn().and_then(|child| child.wait_with_output());
    if let Ok(output) = &result {
        let stdout = String::from_utf8_lossy(&output.stdout);
        // Keep the helper's output in our log.
        print!("{stdout}");
        note_route(nightlight_core::parse_route(&stdout));
    }

    match result.map(|output| output.status) {
        Ok(status) if status.success() => {
            println!("backend: helper applied {args:?}");
            if installs {
                forget_host_helper();
                // The setup makes the change even if it can't install anything. Don't
                // run it again, or every change would ask for a password.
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
            eprintln!("backend: helper exited with {status} (args: {args:?})");
            forget_host_helper();
            Err(match status.code() {
                Some(PKEXEC_DISMISSED) => Failure::Auth,
                // From the setup script this code could mean something else.
                Some(code) if !installs && code == i32::from(nightlight_core::EXIT_PARTIAL) => {
                    Failure::Partial
                }
                // If the program is gone, it is probably being upgraded. That is worth
                // retrying soon.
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

/// Remembers whether changes make the screen flicker, so the windows can say so.
/// A change that was already showing tells us nothing.
fn note_route(route: Option<nightlight_core::Route>) {
    use nightlight_core::Route;
    match route {
        Some(Route::Bounced) => config::store_flickers(true),
        Some(Route::Borrowed) => config::store_flickers(false),
        Some(Route::Unchanged) | None => {}
    }
}

const FADE: Duration = Duration::from_millis(1000);

/// Short, so the screen follows the slider.
const PREVIEW_FADE: Duration = Duration::from_millis(120);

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

/// Callers must hold the apply lock.
pub(super) fn apply_unlocked(state: TintState, brightness: f32) -> Result<(), Failure> {
    run_helper(&tint_args(state, brightness, FADE))
}

/// How long to stop previewing after a preview fails. It usually means this
/// machine can't change the screen without a blink.
const PREVIEW_PAUSE: Duration = Duration::from_secs(30);

static PREVIEW_FAILED_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Shows the slider's position while it is dragged.
///
/// Never shows a prompt, runs the setup or blinks the screen. `--live` makes the
/// helper refuse if it would have to. Nothing is recorded, so our other
/// processes leave the screen alone until the slider is released.
pub(super) fn preview_now(kelvin: u32, brightness: f32) {
    let paused = locked(&PREVIEW_FAILED_AT).is_some_and(|at| at.elapsed() < PREVIEW_PAUSE);
    if paused || would_prompt() {
        return;
    }
    let (program, installs) = privileged_program();
    if installs {
        return;
    }
    let mut command = host_command("pkexec");
    command
        .arg(&program)
        .args(tint_args(Some(kelvin), brightness, PREVIEW_FADE))
        .arg("--live")
        .args(session_vt_args())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let shown = with_apply_lock(|| command.status().is_ok_and(|status| status.success()));
    if !shown {
        *locked(&PREVIEW_FAILED_AT) = Some(Instant::now());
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
