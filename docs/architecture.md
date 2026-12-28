<!-- SPDX-License-Identifier: MPL-2.0 -->
# Architecture

How the code is laid out, for anyone working on it. For how the app changes
the screen colors at all, see [How it works](../README.md#how-it-works) in the
README. For the Flatpak build, see [flatpak-design.md](flatpak-design.md).

## Crates

Three crates, so the part that runs as root stays small and separate from the
GUI:

| Crate | Runs as | Does |
| --- | --- | --- |
| [`nightlight-core`](../crates/nightlight-core) | library | Color math ([`gamma.rs`](../crates/nightlight-core/src/gamma.rs)), DRM writes ([`drm.rs`](../crates/nightlight-core/src/drm.rs)), the VT switching fallback ([`vt.rs`](../crates/nightlight-core/src/vt.rs)) |
| [`nightlight-helper`](../crates/nightlight-helper) | root (via `pkexec`) | Small CLI: reads `--temp`/`--brightness` and calls core |
| [`cosmic-ext-nightlight`](../crates/cosmic-ext-nightlight) | your user | The settings window (default), `--applet`, and optional `--daemon`; calls the helper |

The applet, the settings window and the daemon can each run the schedule. They
share a lock and a record of what's on screen in `$XDG_RUNTIME_DIR`, so running
several at once still causes only one change.

## What happens on a tint change

```
daemon/GUI ──pkexec──▶ cosmic-ext-nightlight-helper (root)
                          │ 1. Borrow a copy of COSMIC's display handle
                          └ 2. Write the color curve to each display through it
```

If a display didn't take the change, the fallback runs:

```
│ 1. Switch to a spare VT      (COSMIC releases DRM master)
│ 2. Take DRM master and write the color curve to each display
│ 3. Release DRM master
└ 4. Switch back to your session  (tint stays)
```

## Several processes, one screen

The code for this is in
[`backend/`](../crates/cosmic-ext-nightlight/src/backend). The applet, the
settings window and the daemon all check the schedule every 15 seconds, and any
of them can make a change. They coordinate through a few files in
`$XDG_RUNTIME_DIR`:

| File | Holds |
| --- | --- |
| `cosmic-nightlight-apply.lock` | The lock taken for every change |
| `cosmic-nightlight-shown` | The tint, brightness and displays last applied |
| `cosmic-nightlight-backoff` | The last failure, and when to try again |
| `cosmic-nightlight-displays` | Which displays are lit, and since when |
| `cosmic-nightlight-imported` | When settings were carried over from before 0.7.0 |

There are two ways to make a change. `apply_now` is for something the user just
did. It may show a password prompt, and it ignores earlier failures.
`reconcile` is for the schedule. It does nothing if the record already matches,
and it never shows a prompt.

### When the record can't be trusted

The tint lives in the graphics hardware, so it can disappear without us knowing.
The record is ignored or replaced in these cases:

- **After a suspend.** Waking up clears the tint. The monotonic clock stops
  during a suspend and the wall clock doesn't, so a gap between the two shows
  that one happened. Only the first process to notice applies again.
- **After a new login.** systemd keeps the runtime directory for about 10
  seconds after a logout, but the login screen may have cleared the tint. A
  record older than the compositor's Wayland socket is ignored.
- **When a display lights up.** It can come up without the tint. The record
  lists the lit displays, so a new one counts as a change.

Applying again costs little when the tint is still there. The helper reads the
hardware first and skips the VT switch if nothing needs to change.

### When to leave the screen alone

A VT switch at the wrong moment does real damage, so `reconcile` waits:

- **While displays are being plugged in.** cosmic-comp can lose the GPU if the
  VT switches while it is setting up a display. On a laptop with Intel and
  NVIDIA graphics, every screen stayed black until a reboot. The lit displays
  have to stay the same for 30 seconds first, and a failed try isn't repeated.
- **After a display is unplugged.** The others keep their tint, so only the
  record is updated.
- **While every display is asleep.** Switching the VT wakes the screen, and
  cosmic-idle doesn't notice, so it would stay lit until someone touches the
  machine.

### After a failure

| Failure | First retry | Longest wait |
| --- | --- | --- |
| The user dismissed the password prompt | 1 hour | 6 hours |
| Only some displays changed | 5 seconds | 40 seconds, then it gives up |
| Anything else | 5 seconds | 5 minutes |

The wait doubles each time. For why a dismissed prompt is treated differently,
see [flatpak-design.md](flatpak-design.md#what-happens-when-the-user-says-no).
