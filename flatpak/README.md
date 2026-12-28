<!-- SPDX-License-Identifier: MPL-2.0 -->
# Building the flatpak

For how the flatpak works, see [flatpak-design.md](../docs/flatpak-design.md).

Run every command here from the `flatpak/` folder.

## Set up once

Install the build tools:

```sh
sudo apt install flatpak-builder
flatpak install flathub com.system76.Cosmic.BaseApp \
    org.freedesktop.Platform//25.08 org.freedesktop.Sdk//25.08 \
    org.freedesktop.Sdk.Extension.rust-stable//25.08
```

Flatpak builds have no network, so every Rust dependency has to be listed in
`cargo-sources.json` first. Download the script that writes that file:

```sh
python3 -m venv venv
./venv/bin/pip install aiohttp==3.14.5 tomlkit==0.15.2
curl -sSLO https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/41c20aa10819cdb2a4f3ca171758a96d1955c018/cargo/flatpak-cargo-generator.py
echo "0a2db6be87d75910facef28ab46d4d6460802e8419ab850d0caa6a364d26b380  flatpak-cargo-generator.py" | sha256sum --check --strict
```

[`build-flatpak.yml`](../.github/workflows/build-flatpak.yml) uses the same
versions. If you change them, change both places.

## Build your local copy

```sh
./venv/bin/python flatpak-cargo-generator.py ../Cargo.lock -o cargo-sources.json &&
python3 generate-local-manifest.py &&
flatpak-builder --force-clean --user --install build io.github.cosmic_ext_nightlight.local.json
```

This builds and installs the code in your working folder, including changes you
haven't committed. Run all three commands each time, so the dependency list and
the manifest are never out of date.

## Files

| File | What it is |
| --- | --- |
| `io.github.cosmic_ext_nightlight.json` | The main manifest. It builds a tagged release from GitHub. |
| `generate-local-manifest.py` | Makes a copy of the main manifest that builds your working folder instead |
| `io.github.cosmic_ext_nightlight.local.json` | That copy. Generated, not committed. |
| `cargo-sources.json` | The Rust dependencies. Generated, not committed. |

To change permissions or build steps, edit the main manifest.

## Update the COSMIC Store

The Store builds the app from its own copy of the manifest, in
[pop-os/cosmic-flatpak](https://github.com/pop-os/cosmic-flatpak). After each
release:

1. Find the commit the release tag points to:

   ```sh
   git rev-parse 'vX.Y.Z^{}'
   ```

2. Put the tag and that commit in `io.github.cosmic_ext_nightlight.json`. This has
   to come after tagging, because a commit can't contain its own hash.
3. List the dependencies of that release, not of your working folder:

   ```sh
   git show vX.Y.Z:Cargo.lock > /tmp/Cargo.lock
   ./venv/bin/python flatpak-cargo-generator.py /tmp/Cargo.lock -o cargo-sources.json
   ```

4. Check that it builds:

   ```sh
   flatpak-builder --force-clean --user --install build io.github.cosmic_ext_nightlight.json
   ```

5. Copy the manifest and `cargo-sources.json` to
   `app/io.github.cosmic_ext_nightlight/` in cosmic-flatpak, and open a pull
   request there.

> Don't skip step 2. With an old tag the build still succeeds, but the Store
> ships the previous release.
