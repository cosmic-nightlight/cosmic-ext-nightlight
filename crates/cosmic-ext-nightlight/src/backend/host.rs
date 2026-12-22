// SPDX-License-Identifier: MPL-2.0

//! Running programs on the host, from inside or outside the flatpak sandbox.

use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;

/// True when we are running inside a flatpak sandbox.
///
/// This changes two things. The helper cannot ship *inside* the sandbox and be
/// run from there — setting gamma needs DRM master, which needs `CAP_SYS_ADMIN`,
/// which no sandbox permission grants — so it has to live on the host and be
/// reached through `flatpak-spawn --host`. And because our `/usr` is the flatpak
/// runtime rather than the host's, we cannot stat the host's copy directly.
pub fn in_flatpak() -> bool {
    static IN_FLATPAK: OnceLock<bool> = OnceLock::new();
    *IN_FLATPAK.get_or_init(|| std::path::Path::new("/.flatpak-info").exists())
}

/// Launches a host program and returns immediately, without waiting for it.
///
/// For handing the user off to another application, where the point is that they
/// go and do something there — so the child outliving us is correct, and a
/// window that blocked until they were done would be a bug.
///
/// Sandboxed this needs `flatpak-spawn --host`: the program lives on the host,
/// not in the runtime, and reaching it needs no permission we don't already hold
/// for the helper.
///
/// `activation_token`, when there is one, lets the program's window to the
/// front. The token travels in `XDG_ACTIVATION_TOKEN`, which
/// `flatpak-spawn --host` does not forward from our own environment, so
/// sandboxed it goes on the command line instead.
pub fn spawn_on_host(
    program: &str,
    args: &[&str],
    activation_token: Option<&str>,
) -> Result<(), String> {
    host_command(program, activation_token)
        .args(args)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("could not start {program}: {err}"))
}

/// The exit status clap gives arguments it does not recognise.
const USAGE_ERROR: i32 = 2;

/// As [`spawn_on_host`], for a program whose newer versions take arguments its
/// older ones refuse. `attempts` runs from most to least wanted; each is tried
/// only once the one before it has exited with a usage error.
///
/// For COSMIC Settings, which grew deeper page subcommands than the ones
/// released. It parses its arguments before looking for a running instance, so
/// an older one refuses straight away, and without raising or opening a window,
/// which leaves the activation token unspent for the next attempt. A newer one
/// either stays open or hands the page to the running instance and exits
/// cleanly; either way nothing more is tried. `flatpak-spawn --host` passes the
/// exit status through, so this works the same sandboxed.
///
/// Every attempt but the last has its stderr dropped, so an older version's
/// usage message does not land in our log as if something had gone wrong.
/// Waiting happens on its own thread, which may outlive the window: it stays
/// until COSMIC Settings closes when we were the ones to start it.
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

    let mut child = host_command(program, activation_token.as_deref())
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

/// The command for running `program` on the host, carrying `activation_token`
/// as described at [`spawn_on_host`].
pub(super) fn host_command(program: &str, activation_token: Option<&str>) -> Command {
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

/// Runs `test <flag> <path>` on the host, for probing paths our own filesystem
/// view cannot see. Any failure to even launch the probe counts as "no".
fn host_test(flag: &str, path: &str) -> bool {
    Command::new("flatpak-spawn")
        .args(["--host", "test", flag, path])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Whether the host has something to run at `path`.
pub(super) fn host_has_executable(path: &str) -> bool {
    host_test("-x", path)
}

/// As [`host_has_executable`], for a file that is meant to be read rather than
/// run — the polkit rule is `0644`, so `test -x` would miss it.
pub(super) fn host_has_file(path: &str) -> bool {
    host_test("-f", path)
}

/// Whether `dir` is a directory on the host. Answerable even about one closed to
/// us, since stat-ing a directory needs search permission on its parent rather
/// than on the directory itself.
pub(super) fn host_has_dir(dir: &str) -> bool {
    host_test("-d", dir)
}

/// Whether the host lets *us* look inside `dir`. On a directory the execute bit
/// is search permission, which is what every stat of a path below it needs.
pub(super) fn host_can_search(dir: &str) -> bool {
    host_test("-x", dir)
}

/// One of our own `/app/libexec` programs, named by its path *on the host* —
/// our sandbox-internal paths mean nothing to a process spawned outside.
///
/// `/.flatpak-info` records the location as `app-path`, already resolved to the
/// running commit, so this needs to know neither where flatpak keeps its
/// installations (per-user or system) nor which commit is current.
pub(super) fn bundled_host_path(program: &str) -> Option<String> {
    let info = std::fs::read_to_string("/.flatpak-info").ok()?;
    let app_path = info
        .lines()
        .find_map(|line| line.trim().strip_prefix("app-path="))?;
    Some(format!("{app_path}/libexec/{program}"))
}
