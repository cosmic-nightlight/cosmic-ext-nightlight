<!-- SPDX-License-Identifier: MPL-2.0 -->
# Building from source

You'll need a Rust toolchain and these packages (Debian and Ubuntu names):

```sh
sudo apt install build-essential pkg-config libdrm-dev libxkbcommon-dev \
    libwayland-dev libfontconfig-dev libexpat1-dev
```

Then run:

```sh
./scripts/install.sh --gui     # build and install everything
./scripts/uninstall.sh         # remove it all again
```

## Running the helper directly

```sh
pkexec /usr/local/bin/cosmic-ext-nightlight-helper --temp 3500    # warm tint
pkexec /usr/local/bin/cosmic-ext-nightlight-helper --temp 4000 --brightness 0.9
pkexec /usr/local/bin/cosmic-ext-nightlight-helper --off          # reset
```

## Using the systemd service

The service runs your schedule without the applet. The native packages include it.
From a source install, copy it over first:

```sh
mkdir -p ~/.config/systemd/user
cp systemd/cosmic-ext-nightlight.service ~/.config/systemd/user/
systemctl --user daemon-reload
```

Then turn it on:

```sh
systemctl --user enable --now cosmic-ext-nightlight.service
```

## Changing the code

[architecture.md](architecture.md) explains how the code is laid out.

## Packaging

- [PACKAGING.md](../PACKAGING.md) covers the `.deb`, `.rpm`, Arch and Nix packages.
- [flatpak/README.md](../flatpak/README.md) covers building the flatpak.
- [flatpak-design.md](flatpak-design.md) explains how the flatpak works.
- [cosmic-store.md](cosmic-store.md) covers the COSMIC Store listing.
