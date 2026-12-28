<!-- SPDX-License-Identifier: MPL-2.0 -->
# How the flatpak works

This explains how the flatpak changes the screen from inside a sandbox, and the
parts that are easy to break. To build it, see
[flatpak/README.md](../flatpak/README.md).

- [The short version](#the-short-version)
- [The host setup](#the-host-setup)
- [Password prompts](#password-prompts)
- [Security](#security)
- [Updating the helper](#updating-the-helper)
- [Cleaning up after an uninstall](#cleaning-up-after-an-uninstall)
- [Replacing the flatpak from before 0.7.0](#replacing-the-flatpak-from-before-070)
- [Sandbox permissions](#sandbox-permissions)
- [Sandbox quirks](#sandbox-quirks)

## The short version

Changing the screen's colors needs root, and no flatpak permission gives an app
root. So the app asks the host to run a small helper program:

```
app (sandbox) → flatpak-spawn --host → pkexec → helper (host, root)
```

The first time you turn Night Light on, it asks for your password once and
installs that helper on the host. After that, changes don't need a password.

This would all go away if COSMIC let apps change the screen's colors. That is
tracked in [cosmic-comp#2059](https://github.com/pop-os/cosmic-comp/issues/2059).

## The host setup

[`flatpak-host-setup.sh`](../scripts/flatpak-host-setup.sh) ships inside the
flatpak and runs on the host as root. It installs:

| Path on the host | What it is |
| --- | --- |
| `/usr/local/bin/cosmic-ext-nightlight-helper` | The helper |
| `/etc/polkit-1/rules.d/49-cosmic-ext-nightlight.rules` | Lets `wheel` and `sudo` members run the helper without a password |
| `/var/lib/cosmic-ext-nightlight/` | The script that removes all of this after an uninstall |
| `/etc/systemd/system/cosmic-ext-nightlight-cleanup.path` and `cosmic-ext-nightlight-cleanup@.service` | Run that script |

There are two ways it gets started:

- **The first change you make.** That change needs a password anyway, so the app
  runs the setup instead of the helper. The setup installs everything, then
  passes the change on to the helper. See `privileged_program` in
  [`helper.rs`](../crates/cosmic-ext-nightlight/src/backend/helper.rs).
- **The settings window.** Picking a schedule starts the setup. There is also a
  **Set Up** row at the top, for anyone who dismissed the first prompt. It
  disappears once the setup is done.

If the setup can't write to the host, the change still goes through. The app then
uses the copy of the helper inside the flatpak, which asks for a password every
time. It doesn't try the setup again until it restarts, unless you click
**Set Up**.

### Finding the helper

[`setup.rs`](../crates/cosmic-ext-nightlight/src/backend/setup.rs) looks in this
order:

1. `/usr/bin`, where the native packages put it
2. `/usr/local/bin`, where the setup puts it
3. The copy inside the flatpak

It skips an installed helper that is too old if there is a newer one. Only an
up-to-date installed helper is remembered. Anything else is looked up again each
time, so the app notices the setup right away without a restart.

## Password prompts

Only something you do can open a password prompt. Scheduled changes never do.
Until the setup is done, the schedule is set aside, and it comes back afterwards.
Users outside `wheel` and `sudo` need a password for every change, so for them
scheduled changes don't happen at all.

### What happens when the user says no

Several changes can be waiting behind one prompt, for example if you move a slider
while the prompt for the toggle is open. Two rules stop that from turning into a
row of prompts:

- **One at a time.** Everything that needs a password waits for the same lock,
  including the setup.
- **One "no" covers everything asked before it.** Changes already waiting are
  dropped. Anything you do afterwards asks again.

The applet, the settings window and the background service are separate
processes, so the answer is saved in a file they share. It also holds off
scheduled changes for an hour, doubling up to six. Other failures are retried
after a few seconds, because they often clear up on their own. See
[`backoff.rs`](../crates/cosmic-ext-nightlight/src/backend/backoff.rs).

`pkexec` exits with 127 both when the user isn't allowed and when it can't run the
program. The app tells them apart by checking whether the program is still there.

## Security

The polkit rule lets a program run as root without a password, so that program
must be one the user can't modify.

**Never point the polkit rule at the helper inside the flatpak.** The Store
installs apps in the user's home folder. Any program running as that user could
replace the helper there and get root. This is why the setup copies it to
`/usr/local/bin`, which only root can write to.

**Never let the setup run without a password.** It would open the same hole,
since the setup copies the helper from the home folder.

**One risk remains.** A malicious program already running as the user could
replace the helper or the setup script inside the flatpak before the setup runs.
The user would then type their password and install the bad copy. The app can't
detect this, because the same program could replace the check. Running
`install.sh` from a downloaded folder carries the same risk. A system-wide
flatpak install doesn't, because only root can change those files.

The setup doesn't show up in the flatpak manifest, so tell reviewers about it
when submitting the app.

## Updating the helper

Updating the flatpak doesn't update the helper on the host. To know when it's too
old, the helper has a **contract number**, separate from the app version:

```
$ cosmic-ext-nightlight-helper --version
cosmic-ext-nightlight-helper 0.8.0 (contract 7)
```

If the number is lower than the app needs, the settings window shows an
**Update** row, and the next change you make runs the setup again.

The number is `HELPER_CONTRACT` in
[`nightlight-core`](../crates/nightlight-core/src/lib.rs), next to a history of
each bump. Every bump costs each flatpak user a password prompt, so only raise it
when:

- An older helper would get something wrong. For example, an argument was
  renamed, or the app now needs a new one.
- A fix in the helper has to reach people who are already set up.

## Cleaning up after an uninstall

Flatpak doesn't let an app run anything when it's uninstalled, so the helper would
stay on the host for good. The setup installs
[`flatpak-host-cleanup.sh`](../scripts/flatpak-host-cleanup.sh) to remove it.

systemd runs the script when a flatpak install folder changes, and at every boot
in case it missed something. If the app is gone, the script resets the screen,
then removes the helper, the rule and itself.

It's careful about when to act:

| Situation | What it does |
| --- | --- |
| The app was updated or quickly reinstalled | Nothing. It waits 5 seconds, then sees the app is still there. |
| Another user still has the app | Nothing. All users share one helper. |
| A home folder or drive isn't mounted | Nothing. The app could still be installed there. |
| `install.sh` has since put its own helper there | Leaves the helper and rule, and removes only itself. |
| It's running at boot | Cleans up without resetting the screen, which could disturb the login screen. |

The script runs as root but looks at folders that users can write to. It must only
check whether things exist there, and never read or run anything from them.

The helper is deleted before the rule. The other way around, an applet that is
still running could ask for a password.

[`test-flatpak-cleanup.sh`](../scripts/test-flatpak-cleanup.sh) tests the cleanup without touching
your system.

## Replacing the flatpak from before 0.7.0

The app ID changed in 0.7.0, so flatpak treats the old version as a different app
and keeps both. The new version removes the old one itself:

1. It copies over the user's settings, panel and dock entries, keyboard shortcut
   and autostart entry.
2. It waits until the new host setup is done, if the old version had one. That
   setup removes the old cleanup script, which would otherwise reset the screen
   when the old flatpak goes.
3. It uninstalls the old flatpak without asking. A system-wide install stays if
   the user isn't an administrator.

This only runs for people who have settings from the old version, and it stops
checking once the old flatpak is gone. See
[`old_flatpak.rs`](../crates/cosmic-ext-nightlight/src/backend/old_flatpak.rs).

## Sandbox permissions

| Permission | Why |
| --- | --- |
| `--socket=wayland`, `--share=ipc`, `--device=dri` | Show the window and draw it with the GPU. `dri` is not used for the tint. |
| `--talk-name=org.freedesktop.Flatpak` | Run the helper and other programs on the host |
| `--talk-name=com.system76.CosmicSettingsDaemon` | Ask to be told when the theme changes |
| `--talk-name=com.system76.CosmicSettingsDaemon.Config.*` | Receive those theme changes |
| `--filesystem=xdg-config/cosmic:rw` | Save settings, and see whether the applet is on the panel |
| `--filesystem=xdg-config/autostart:create` | The **Run in Background** switch |

Both `CosmicSettingsDaemon` names are needed. Without the `Config.*` one, nothing
reports an error, but the applet keeps its old colors when you switch between
light and dark.

## Sandbox quirks

These aren't documented anywhere, and were found by testing:

- `flatpak-spawn --host` doesn't pass on environment variables. The helper can't
  see `XDG_VTNR`, so the app sends it as `--session-vt`.
- The app's flatpak processes share `$XDG_RUNTIME_DIR`, but a native package
  can't see the files the flatpak puts there. Running both at once means two
  schedules that don't know about each other.
- `app-path` in `/.flatpak-info` is the flatpak's real folder on the host. The app
  uses it to find its bundled helper and setup script.
- `pkexec` picks the text of its password prompt by the program's path. Ours
  changes with every flatpak build, so the prompt can't explain itself. The
  **Set Up** row does that instead.
- Fedora Atomic keeps `/usr/local` in `/var/usrlocal`, and polkit sees that real
  path. The polkit rule has to allow both, or every change asks for a password.
