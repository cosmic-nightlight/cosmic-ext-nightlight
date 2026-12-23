<!-- SPDX-License-Identifier: MPL-2.0 -->
# Debugging Night Light

## Read the log

```sh
journalctl --user -b | grep -E 'nightlight|backend: '
```

To watch it live, use `journalctl --user -f` in place of `journalctl --user -b`,
then change the tint.

| If you see | It means |
| --- | --- |
| `route borrowed` | The colors changed without a flicker |
| `route bounced` | Your system needs the method that flickers |
| `route unchanged` | The screen already had those colors |
| `it would ask for a password` | The schedule is waiting, because the change needs a password |
| `every connected display is asleep` | The change is waiting for a screen to wake up |
| `apply failed (Auth)` | The password prompt was closed or refused |

## Try the helper directly

The helper is the part that changes the screen. Running it yourself shows whether
the problem is there or in the app.

```sh
pkexec /usr/bin/cosmic-ext-nightlight-helper --temp 3500    # warm the screen
pkexec /usr/bin/cosmic-ext-nightlight-helper --temp 4000 --brightness 0.9
pkexec /usr/bin/cosmic-ext-nightlight-helper --off          # back to normal
```

For the Flatpak or a source install, use `/usr/local/bin` in place of `/usr/bin`.
These paths don't exist on NixOS.

## Common problems

### The screen is stuck with a tint

Run the `--off` command above.

### It asks for a password every time

- Check that `groups` lists `sudo` or `wheel`. Other accounts are always asked.
- On the Flatpak, open **Night Light Settings** and click **Set Up** or
  **Update** if it's there.
- On Fedora Atomic, you may have an
  [old permission file](../flatpak/README.md#repeated-password-prompts-on-fedora-atomic).

### The schedule doesn't run

The applet has to be on your panel or dock, or **Run in Background** has to be on
in Settings.

### A monitor didn't get the tint

Give it a minute after plugging it in. If it still has no tint, turn Night Light
off and on again.

## Open an issue

[Open an issue](https://github.com/cosmic-nightlight/cosmic-ext-nightlight/issues)
and include:

- What you did and what happened
- Your Linux distribution and its version
- The Night Light version, and whether it's the Flatpak or another package
- Your graphics card, and whether you use more than one monitor
- The log from above
