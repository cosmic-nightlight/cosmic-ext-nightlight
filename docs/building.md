<!-- SPDX-License-Identifier: MPL-2.0 -->
# Building Night Light

## Build and install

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

The first build takes a while, since it also builds libcosmic.

Then [add the applet to your panel](../README.md#add-it-to-your-panel).

## Work on the code

```sh
cargo run -p cosmic-ext-nightlight    # open the settings window
cargo test --workspace
cargo clippy --workspace --all-targets
cargo fmt --all
```

Changing the screen needs the helper installed, so run `./scripts/install.sh`
once first. Run it again if you change `nightlight-core` or `nightlight-helper`.

[architecture.md](architecture.md) shows where things are in the code. If you use
AI to write code or a pull request, have it follow [AGENTS.md](../AGENTS.md).

## Use the systemd service

Every package except the Flatpak includes this service. From a source install, copy
it over first:

```sh
mkdir -p ~/.config/systemd/user
cp systemd/cosmic-ext-nightlight.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now cosmic-ext-nightlight.service
```

## Build a package

- **`.deb`, `.rpm`, Arch and Nix:** [PACKAGING.md](../PACKAGING.md)
- **Flatpak:** [flatpak/README.md](../flatpak/README.md)

For how the flatpak works, see [flatpak-design.md](flatpak-design.md). For the
COSMIC Store listing, see [cosmic-store.md](cosmic-store.md).
