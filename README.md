<!-- SPDX-License-Identifier: MPL-2.0 -->
<div align="center">
  <img src="data/icons/hicolor/scalable/apps/io.github.cosmic_ext_nightlight.svg" width="96" alt="">
  <h1>Night Light for COSMIC™</h1>
  <p>Warmer screen colors at night, right from your COSMIC panel.</p>
  <p>
    <a href="#install">Install</a> ·
    <a href="#using-it">Using it</a> ·
    <a href="#good-to-know">Good to know</a> ·
    <a href="#more-docs">More docs</a>
  </p>
</div>

<div align="center">
<table>
<tr>
<td align="center">
<img src="docs/screenshots/applet_light.png#gh-light-mode-only" height="300" alt="Night Light applet popup">
<img src="docs/screenshots/applet_dark.png#gh-dark-mode-only" height="300" alt="Night Light applet popup">
</td>
<td align="center">
<img src="docs/screenshots/settings_light.png#gh-light-mode-only" height="300" alt="Night Light settings window">
<img src="docs/screenshots/settings_dark.png#gh-dark-mode-only" height="300" alt="Night Light settings window">
</td>
</tr>
</table>
</div>

Turn it on when you want it, or let it follow the sunset. It can dim the screen
too.

This is an unofficial community project. It isn't made or endorsed by System76.

## Install

### Pop!_OS and Ubuntu

1. Download the latest `cosmic-ext-nightlight_*.deb` from the
   [Releases](https://github.com/cosmic-nightlight/cosmic-ext-nightlight/releases)
   page.
2. Open it with the **COSMIC Store** and click **Install**.
3. [Add it to your panel](#add-it-to-your-panel).

### Other systems

<details>
<summary><b>Fedora</b></summary>

You'll need Fedora 44 or newer. Download the latest `cosmic-ext-nightlight-*.rpm`
from the [Releases](https://github.com/cosmic-nightlight/cosmic-ext-nightlight/releases)
page and run:

```sh
sudo dnf install ./cosmic-ext-nightlight-*.rpm
```

On Fedora Atomic, use the Flatpak below instead.

</details>

<details>
<summary><b>Arch Linux</b></summary>

Download the latest `cosmic-ext-nightlight-*.pkg.tar.zst` from the
[Releases](https://github.com/cosmic-nightlight/cosmic-ext-nightlight/releases)
page and run:

```sh
sudo pacman -U ./cosmic-ext-nightlight-*.pkg.tar.zst
```

If you have an older version installed, type `y` when pacman asks to remove
`cosmic-nightlight`.

</details>

<details>
<summary><b>NixOS</b></summary>

**New to flakes?** Follow the [step by step guide](docs/nixos.md#new-to-flakes)
instead.

Add this line inside `inputs` in `/etc/nixos/flake.nix`:

```nix
cosmic-ext-nightlight.url = "github:cosmic-nightlight/cosmic-ext-nightlight/v0.7.0";
```

Add `cosmic-ext-nightlight` to the list after `outputs = {`, and add these two
lines inside your system's `modules = [ ... ]` list:

```nix
cosmic-ext-nightlight.nixosModules.default
{ programs.cosmic-ext-nightlight.enable = true; }
```

Then rebuild as you normally do. See [docs/nixos.md](docs/nixos.md) for updating
and the Nightly build.

</details>

<details>
<summary><b>Flatpak</b> (any system except NixOS)</summary>

Download the latest `cosmic-ext-nightlight-*.flatpak` from the
[Releases](https://github.com/cosmic-nightlight/cosmic-ext-nightlight/releases)
page and run:

```sh
flatpak install --user ./cosmic-ext-nightlight-*.flatpak
```

Then open **Night Light Settings** from your app launcher and click **Set Up**
(or **Update**).

**Upgrading from 0.6 or earlier?** Run this instead. Your settings and panel icon
carry over.

```sh
flatpak uninstall io.github.cosmic_nightlight && flatpak install --user ./cosmic-ext-nightlight-*.flatpak
```

**Last ran 0.5.1 or earlier?** Also remove its old helper:

```sh
sudo rm -f /usr/local/bin/cosmic-nightlight-helper /etc/polkit-1/rules.d/49-cosmic-nightlight.rules
```

**To uninstall,** run `flatpak uninstall io.github.cosmic_ext_nightlight`. This
also removes the helper.

</details>

To build it yourself, see [docs/building.md](docs/building.md).

### Add it to your panel

Open **COSMIC Settings → Desktop → Panel** (or **Dock**)
**→ Configure applets → Add applet → Night Light**.

## Using it

Click the Night Light icon to turn it on or off and set the warmth.

Click **Night Light Settings…** to change the brightness, pick a schedule or add
a keyboard shortcut.

<details>
<summary><b>Schedules</b></summary>

- **Sunset to Sunrise** follows the sun. It uses your time zone, so it never asks
  for your location.
- **Custom Schedule** turns it on and off at times you pick.
- **Off** leaves it up to you.

If you switch it on or off by hand, the schedule takes over again at its next
change.

</details>

<details>
<summary><b>Running a schedule without the applet</b></summary>

The applet runs your schedule while it's on your panel or dock. If you remove it,
turn on **Run in Background** in Settings. The option appears once the applet is
gone.

If you'd rather use systemd (not available with the Flatpak):

```sh
systemctl --user enable --now cosmic-ext-nightlight.service
```

</details>

## Good to know

- You need to be an administrator on your computer (in the `wheel` or `sudo`
  group).
- On some systems the screen flickers for a second or two when the tint changes.
- It doesn't work on Asahi Linux (Apple Silicon Macs) yet. See [#57].

<details>
<summary><b>Smaller things</b></summary>

- A monitor you plug in can take up to a minute to get the tint.
- Sunset to Sunrise can be off by a few minutes, since it goes by your time zone.
  Use a **Custom Schedule** if you want exact times.
- The app is English-only for now. [Translations are welcome](docs/translating.md).
- This project was called `cosmic-nightlight` before 0.7.0.

</details>

## How it works

<details>
<summary><b>Why COSMIC needs its own night light app</b></summary>

COSMIC won't have a built-in night light until Epoch 3 ([cosmic-epoch#2498]). The
usual tools (`redshift`, `gammastep`, `wlsunset`) don't work on it either, because
COSMIC doesn't support the Wayland protocol they need yet ([cosmic-comp#764]).

So this app writes the colors straight to the kernel's display driver (DRM).

</details>

<details>
<summary><b>How it changes the colors</b></summary>

COSMIC holds an exclusive lock on the display (DRM master), so normally nothing
else can change it. A small helper that runs as root borrows a copy of COSMIC's
own handle to the display and writes the colors through that.

If that doesn't work on your system, the helper falls back to the method used by
[jjo/drm-colortemp]. It switches to another virtual terminal so COSMIC lets go of
the lock, writes the colors and switches back. This is what causes the flicker.

The color curve uses Tanner Helland's color temperature formula.

</details>

## More docs

- [Debugging](docs/debugging.md) if something isn't working
- [NixOS](docs/nixos.md) for updating, the Nightly build and a flakes guide
- [Building](docs/building.md) from source
- [Translating](docs/translating.md) into your language, no coding needed
- [Architecture](docs/architecture.md) for how the code is laid out
- [Packaging](PACKAGING.md) for the `.deb`, `.rpm`, Arch and Nix packages

---

MPL-2.0

If Night Light helps you, a star helps other people find it.

[cosmic-comp#764]: https://github.com/pop-os/cosmic-comp/issues/764
[cosmic-epoch#2498]: https://github.com/pop-os/cosmic-epoch/issues/2498
[jjo/drm-colortemp]: https://github.com/jjo/drm-colortemp
[#57]: https://github.com/cosmic-nightlight/cosmic-ext-nightlight/issues/57
