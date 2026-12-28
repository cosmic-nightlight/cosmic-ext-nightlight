<!-- SPDX-License-Identifier: MPL-2.0 -->
<div align="center">
  <img src="data/icons/hicolor/scalable/apps/io.github.cosmic_ext_nightlight.svg" width="96" alt="">
  <h1>Night Light for COSMIC™</h1>
  <p>
    <a href="#install">Install</a> ·
    <a href="#using-it">Using It</a> ·
    <a href="#for-contributing">Contributing</a>
  </p>
</div>

Night Light is an applet for the COSMIC desktop that warms your screen's colors
at night to cut blue light. It can follow your local sunset and sunrise or a
schedule you set, and it can also dim the screen when the night light turns on.

COSMIC won't have a built-in night light until Epoch 3 ([cosmic-comp#2059]).
The usual tools (`redshift`, `gammastep`, `wlsunset`) don't work on it either.

<a id="how-it-works"></a>
<details>
<summary><b>See how it works</b></summary>
<br>
<dl><dd>

COSMIC doesn't support the Wayland protocol that night light tools use to
change screen colors yet ([cosmic-comp#764]), so this app writes the colors
straight to the kernel's display driver (DRM) instead.

COSMIC holds an exclusive lock on the display (DRM master), so normally nothing
else can change it. A root helper borrows a copy of COSMIC's own handle to the
display and writes the colors through that, which the kernel then treats as coming from COSMIC. 

If that doesn't work on your system, the helper falls back to the method used
by [jjo/drm-colortemp]. It switches to another virtual terminal (which causes the flicker) so COSMIC lets
go of the lock, writes the colors, and switches back.

The color curve uses Tanner Helland's color temperature formula.

</dd></dl>
</details>

This is an unofficial community project. It isn't made or endorsed by System76.

> This project was called `cosmic-nightlight` before 0.7.0.

## Screenshots

<div align="center">
<table>
<tr>
<td align="center">
<img src="docs/screenshots/applet_light.png#gh-light-mode-only" height="300" alt="Night Light applet popup">
<img src="docs/screenshots/applet_dark.png#gh-dark-mode-only" height="300" alt="Night Light applet popup">
<br><sub>The panel popup, with the on/off toggle and warmth slider</sub>
</td>
<td align="center">
<img src="docs/screenshots/settings_light.png#gh-light-mode-only" height="300" alt="Night Light settings window">
<img src="docs/screenshots/settings_dark.png#gh-dark-mode-only" height="300" alt="Night Light settings window">
<br><sub>The settings window, with the schedule, warmth and brightness</sub>
</td>
</tr>
</table>
</div>

## Guides

<a id="install"></a>
<details>
<summary><b>Install</b></summary>
<br>
<dl><dd>

**1. Get the package.** On Pop!_OS or Ubuntu:

- Download the latest `cosmic-ext-nightlight_*.deb` from the
  [Releases](https://github.com/cosmic-nightlight/cosmic-ext-nightlight/releases)
  page.
- Open it with the **COSMIC Store** and click **Install**
  (or run `sudo apt install ./cosmic-ext-nightlight_*.deb`).

On another system, open yours below:

<details>
<summary><b>Fedora</b></summary>
<br>
<dl><dd>

You'll need Fedora 44 or newer. Download the latest `cosmic-ext-nightlight-*.rpm`
from the [Releases](https://github.com/cosmic-nightlight/cosmic-ext-nightlight/releases)
page and run:

```sh
sudo dnf install ./cosmic-ext-nightlight-*.rpm
```

On Fedora Atomic, use the Flatpak below instead.

</dd></dl>
</details>

<details>
<summary><b>Arch Linux</b></summary>
<br>
<dl><dd>

Download the latest `cosmic-ext-nightlight-*.pkg.tar.zst` from the
[Releases](https://github.com/cosmic-nightlight/cosmic-ext-nightlight/releases)
page and run:

```sh
sudo pacman -U ./cosmic-ext-nightlight-*.pkg.tar.zst
```

If you have an older version installed, type `y` when pacman asks to remove
`cosmic-nightlight`.

</dd></dl>
</details>

<details>
<summary><b>NixOS</b></summary>
<br>
<dl><dd>

If something doesn't work, please [open an issue](https://github.com/cosmic-nightlight/cosmic-ext-nightlight/issues).
The flatpak doesn't work on NixOS.

If your system uses a flake, add this line inside `inputs` in `/etc/nixos/flake.nix`:

```nix
cosmic-ext-nightlight.url = "github:cosmic-nightlight/cosmic-ext-nightlight/v0.7.0";
```

Add `cosmic-ext-nightlight` to the list after `outputs = {`, and add these two
lines inside your system's `modules = [ ... ]` list:

```nix
cosmic-ext-nightlight.nixosModules.default
{ programs.cosmic-ext-nightlight.enable = true; }
```

Then rebuild as you normally do.

**Updating to a new release:** change `v0.x.x` in the `cosmic-ext-nightlight.url`
line to the new version, then run
`sudo nix flake update cosmic-ext-nightlight --flake /etc/nixos` and rebuild.

**Set up before 0.7.0?** Do the same with the `cosmic-nightlight.url` line, then
run `sudo nix flake update cosmic-nightlight --flake /etc/nixos` and rebuild.

**Trying the Nightly build:** use `nightly` in place of `v0.7.0` in that line.
It gets fixes first but can have bugs. Running the same `nix flake update`
command and rebuilding then brings you the newest one.

<details>
<summary>New to flakes? Step by step</summary>
<br>
<dl><dd>

**1. Turn on flakes.** Add this line to `/etc/nixos/configuration.nix`, inside
the main `{ ... }` block:

```nix
nix.settings.experimental-features = [ "nix-command" "flakes" ];
```

Then run:

```sh
sudo nixos-rebuild switch
```

**2. Create the flake file.** Check which NixOS version you're on:

```sh
nixos-version
```

It prints something like `25.11.1234.abcdef`, and you need the first part
(`25.11` here). Create `/etc/nixos/flake.nix` with this in it, changing `25.11`
to your version:

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-25.11";
    cosmic-ext-nightlight.url = "github:cosmic-nightlight/cosmic-ext-nightlight/v0.7.0";
  };

  outputs = { nixpkgs, cosmic-ext-nightlight, ... }: {
    nixosConfigurations.nixos = nixpkgs.lib.nixosSystem {
      modules = [
        ./configuration.nix
        cosmic-ext-nightlight.nixosModules.default
        { programs.cosmic-ext-nightlight.enable = true; }
      ];
    };
  };
}
```

**3. Install it.**

```sh
sudo nixos-rebuild switch --flake /etc/nixos#nixos
```

Use this command from now on whenever you rebuild your system.

</dd></dl>
</details>

</dd></dl>
</details>

<details>
<summary><b>Flatpak</b> (optional, any system except NixOS)</summary>
<br>
<dl><dd>

Download the latest `cosmic-ext-nightlight-*.flatpak` from the
[Releases](https://github.com/cosmic-nightlight/cosmic-ext-nightlight/releases)
page.

**New install (or updating from 0.7.0+):**

```sh
flatpak install --user ./cosmic-ext-nightlight-*.flatpak
```

**Upgrading from 0.6 or earlier:**

```sh
flatpak uninstall io.github.cosmic_nightlight && flatpak install --user ./cosmic-ext-nightlight-*.flatpak
```

Then open **Night Light Settings** from your app launcher and click **Set Up**
(or **Update**). Your settings and panel icon carry over on an upgrade.

> If you last ran version 0.5.1 or earlier, also remove its old helper:
> `sudo rm -f /usr/local/bin/cosmic-nightlight-helper /etc/polkit-1/rules.d/49-cosmic-nightlight.rules`

To remove it later, run `flatpak uninstall io.github.cosmic_ext_nightlight`. This also
removes the helper.

</dd></dl>
</details>

**2. Add the applet:** **COSMIC Settings → Desktop → Panel** (or **Dock**)
**→ Configure applets → Add applet → Night Light**.

</dd></dl>
</details>

<a id="using-it"></a>
<details>
<summary><b>Using It Guide</b></summary>
<br>
<dl><dd>

Click the applet to turn Night Light on or off and set the warmth.

Click **Night Light Settings…** to change the brightness, add a keyboard shortcut, 
or pick a schedule:

- **Sunset to Sunrise** follows the sunset and sunrise times based on your selected time zone region. 
- **Custom Schedule** turns it on and off at times you pick.
- **Off** stays manual.

If you switch it on or off by hand, the schedule takes over again at its next
change.

**Without the applet:** turn on **Run in Background** in Settings to keep your
schedule running. The option appears only when the applet is not on your panel or dock.

**If the screen gets stuck with a tint:** run this to reset it. For the Flatpak or
a source install, use `/usr/local/bin` in place of `/usr/bin`. Note that it doesn't work on
NixOS.

```sh
pkexec /usr/bin/cosmic-ext-nightlight-helper --off
```

</dd></dl>
</details>

<a id="known-limitations"></a>
<details>
<summary><b>Known Limitations</b></summary>
<br>
<dl><dd>

- On some systems, the screen flickers briefly (1–2 seconds) when the tint
  changes, although most systems don't flicker.
- External monitors that you plug in can take up to a minute to tint.
- Sunset to Sunrise can be off by a few minutes, since it goes by your time
  zone rather than your exact location. If you'd like an exact time, use the **Custom Schedule**.
- Requires admin rights (membership in `wheel` or `sudo`). Without them, it asks
  for a password every time.
- Doesn't work on Asahi Linux (Apple Silicon Macs) yet. See [#57].

</dd></dl>
</details>

## For Contributing

- For adding or updating translations, see [docs/translating.md](docs/translating.md).
- For building or changing the code, see [docs/building.md](docs/building.md).
- For reporting a bug or suggesting an idea, [open an issue](https://github.com/cosmic-nightlight/cosmic-ext-nightlight/issues).

This project is LLM friendly, but please take the time to review, understand, and test your code.

---

MPL-2.0

If Night Light helps you, a star helps other people find it.

[cosmic-comp#764]: https://github.com/pop-os/cosmic-comp/issues/764
[cosmic-comp#2059]: https://github.com/pop-os/cosmic-comp/issues/2059
[jjo/drm-colortemp]: https://github.com/jjo/drm-colortemp
[#57]: https://github.com/cosmic-nightlight/cosmic-ext-nightlight/issues/57
