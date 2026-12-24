// SPDX-License-Identifier: MPL-2.0

//! Running programs on the host, from inside or outside the flatpak sandbox.

use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;

/// Whether we are in the flatpak sandbox, where the host's files and programs
/// are only reachable through `flatpak-spawn --host`.
pub fn in_flatpak() -> bool {
    static IN_FLATPAK: OnceLock<bool> = OnceLock::new();
    *IN_FLATPAK.get_or_init(|| std::path::Path::new("/.flatpak-info").exists())
}

/// Starts a host program without waiting for it.
///
/// `activation_token` lets the program bring its window to the front.
pub fn spawn_on_host(
    program: &str,
    args: &[&str],
    activation_token: Option<&str>,
) -> Result<(), String> {
    host_command_with_token(program, activation_token)
        .args(args)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("could not start {program}: {err}"))
}

/// The exit status clap gives arguments it does not recognise.
const USAGE_ERROR: i32 = 2;

/// Tries each of `attempts` until the program accepts its arguments.
///
/// Older versions of COSMIC Settings don't know every page. They refuse before
/// opening a window, so the activation token is still good for the next try.
///
/// The waiting is done on a thread, which lives as long as the program does.
pub fn spawn_on_host_falling_back(
    program: &'static str,
    attempts: &'static [&'static [&'static str]],
    activation_token: Option<String>,
) -> Result<(), String> {
    let Some((args, rest)) = attempts.split_first() else {
        return Ok(());
    };
    if rest.is_empty() {
        return spawn_on_host(program, args, activation_token.as_deref());
    }

    let mut child = host_command_with_token(program, activation_token.as_deref())
        .args(*args)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("could not start {program}: {err}"))?;

    thread::spawn(move || {
        let refused = child
            .wait()
            .is_ok_and(|status| status.code() == Some(USAGE_ERROR));
        if refused {
            if let Err(err) = spawn_on_host_falling_back(program, rest, activation_token) {
                eprintln!("cosmic-ext-nightlight: {err}");
            }
        }
    });
    Ok(())
}

/// The command for running `program` on the host.
pub(super) fn host_command(program: &str) -> Command {
    host_command_with_token(program, None)
}

/// [`host_command`] with an activation token. `flatpak-spawn` doesn't pass our
/// environment on, so in the sandbox the token goes on the command line.
fn host_command_with_token(program: &str, activation_token: Option<&str>) -> Command {
    if in_flatpak() {
        let mut command = Command::new("flatpak-spawn");
        command.arg("--host");
        if let Some(token) = activation_token {
            command.arg(format!("--env=XDG_ACTIVATION_TOKEN={token}"));
        }
        command.arg(program);
        command
    } else {
        let mut command = Command::new(program);
        if let Some(token) = activation_token {
            command.env("XDG_ACTIVATION_TOKEN", token);
        }
        command
    }
}

/// Runs `test <flag> <path>` on the host. Failing to run it counts as "no".
pub(super) fn host_test(flag: &str, path: &str) -> bool {
    host_command("test")
        .args([flag, path])
        .status()
        .is_ok_and(|status| status.success())
}

/// What `command` printed, or `None` if it could not be run or failed.
pub(super) fn stdout_of(command: &mut Command) -> Option<String> {
    let output = command.stderr(Stdio::null()).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The host's path to one of our own `/app/libexec` programs.
pub(super) fn bundled_host_path(program: &str) -> Option<String> {
    let info = std::fs::read_to_string("/.flatpak-info").ok()?;
    let app_path = info
        .lines()
        .find_map(|line| line.trim().strip_prefix("app-path="))?;
    Some(format!("{app_path}/libexec/{program}"))
}
