<!-- SPDX-License-Identifier: MPL-2.0 -->
# Packaging

How to build the `.deb`, `.rpm`, Arch and Nix packages, and how to make a
release. For the Flatpak, see [flatpak/README.md](flatpak/README.md).

- [Debian and Ubuntu](#debian-and-ubuntu)
- [Fedora](#fedora)
- [Arch Linux](#arch-linux)
- [NixOS](#nixos)
- [Automatic builds](#automatic-builds)
- [Making a release](#making-a-release)
- [What gets installed](#what-gets-installed)
- [Upgrades from before 0.7.0](#upgrades-from-before-070)

## Debian and Ubuntu

Install the build tools:

```sh
sudo apt install build-essential debhelper pkg-config libdrm-dev \
    libxkbcommon-dev libwayland-dev libfontconfig-dev libexpat1-dev
```

You also need a recent Rust from [rustup](https://rustup.rs). The one in Ubuntu
24.04 is too old.

Then build and install it:

```sh
dpkg-buildpackage -b -us -uc -d
sudo apt install ../cosmic-ext-nightlight_*.deb
```

The `-d` skips the check for apt's own Rust packages.

### Building offline

Launchpad PPAs and `sbuild` have no network, so the dependencies have to be
included in the source:

```sh
mkdir -p .cargo
cargo vendor --locked vendor >> .cargo/config.toml
git add vendor .cargo/config.toml
```

The `vendor/` folder is large, so commit it to a packaging branch and not `main`.

## Fedora

The build commands are in the comment at the top of
[`rpm/cosmic-ext-nightlight.spec`](rpm/cosmic-ext-nightlight.spec).

The released `.rpm` is built on Fedora 44, so it only installs on 44 and newer.
To change that, edit the `container:` line in
[`build-rpm.yml`](.github/workflows/build-rpm.yml).

## Arch Linux

To build the released version from [`arch/PKGBUILD`](arch/PKGBUILD):

```sh
cd arch
makepkg -si
```

To build your local copy instead, follow the comment at the top of the PKGBUILD.

An AUR package could start from this file, but it should replace the `SKIP` in
`sha256sums` with a real checksum.

## NixOS

```sh
nix build            # build the package into ./result
nix flake check -L   # also test the NixOS module in a VM
```

- [`nix/package.nix`](nix/package.nix) builds the package. It puts the helper in
  `libexec/` to keep it off `PATH`.
- [`nix/module.nix`](nix/module.nix) sets up `pkexec` and the polkit rule, so the
  app can change the screen without asking for a password.

The version and dependencies come from `Cargo.toml` and `Cargo.lock`, so there is
nothing extra to update. Run `nix flake update` now and then to get a newer
nixpkgs.

## Automatic builds

GitHub Actions builds the packages:

| Package | When it builds |
| --- | --- |
| `.deb` | Every pull request, push to `main` and release tag |
| Nix | Release tags, and when the Nix or Cargo files change |
| `.rpm`, Arch and Flatpak | Release tags only |

You can also start any of them by hand from the Actions tab, which is how to test a
change to the `.rpm`, Arch or Flatpak packaging. Every run except Nix leaves its
package there to download.

Outside of a release tag, [`stamp-dev-version.sh`](scripts/stamp-dev-version.sh)
gives the `.deb`, `.rpm` and Arch package a version like `0.5.1+git23.g426b052`, so
the next release can install over them.

## Making a release

1. Set the new version in all five places:
   - `Cargo.toml`, then run `cargo check` to update `Cargo.lock`
   - `debian/changelog`, with a new entry that isn't marked `UNRELEASED`
   - `data/io.github.cosmic_ext_nightlight.metainfo.xml`, with a new `<release>`
   - `rpm/cosmic-ext-nightlight.spec`
   - `arch/PKGBUILD`
2. Write `docs/release-notes/vX.Y.Z.md`, following
   [the guide](docs/release-notes/README.md).
3. Check that the versions match:

   ```sh
   ./scripts/check-version.sh vX.Y.Z
   ```

4. Commit and push, then tag that commit:

   ```sh
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```

The tag creates the GitHub release and attaches the `.deb`, `.rpm`, Arch package
and Flatpak.

## What gets installed

Paths are for the `.deb`. The other packages install the same main files.

| Path | What it is |
| --- | --- |
| `/usr/bin/cosmic-ext-nightlight` | The app, applet and background service |
| `/usr/bin/cosmic-ext-nightlight-helper` | The helper that changes the screen as root |
| `/usr/share/polkit-1/rules.d/49-cosmic-ext-nightlight.rules` | Lets `wheel` and `sudo` members run the helper without a password |
| `/usr/share/applications/io.github.cosmic_ext_nightlight.desktop` | The applet |
| `/usr/share/applications/io.github.cosmic_ext_nightlight.Settings.desktop` | The settings window |
| `/usr/lib/systemd/user/cosmic-ext-nightlight.service` | The background service, off by default |

The packages also install the app's icons and its COSMIC Store listing.

## Upgrades from before 0.7.0

The app was called `cosmic-nightlight` before 0.7.0, and its ID was
`io.github.cosmic_nightlight`. On first run, it moves the user's settings, panel
and dock entries, keyboard shortcut and autostart entry to the new ID.

For that to work, the packages must keep:

- `io.github.cosmic_nightlight.desktop`. Without it, the applet disappears from
  the panel after the upgrade.
- The old command and service names, as links to the new ones.
- The setting that makes the new package replace the old one.

These can go once nobody is upgrading from 0.6. The Flatpak
[handles this differently](docs/flatpak-design.md#replacing-the-flatpak-from-before-070).
