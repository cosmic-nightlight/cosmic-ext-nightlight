<!-- SPDX-License-Identifier: MPL-2.0 -->
# Night Light on NixOS

Already use a flake? The short version is in the
[README](../README.md#other-systems). The flatpak doesn't work on NixOS.

If something doesn't work, please
[open an issue](https://github.com/cosmic-nightlight/cosmic-ext-nightlight/issues).

## New to flakes

### 1. Turn on flakes

Add this line to `/etc/nixos/configuration.nix`, inside the main `{ ... }` block:

```nix
nix.settings.experimental-features = [ "nix-command" "flakes" ];
```

Then run:

```sh
sudo nixos-rebuild switch
```

### 2. Create the flake file

Check which NixOS version you're on:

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

### 3. Install it

```sh
sudo nixos-rebuild switch --flake /etc/nixos#nixos
```

Use this command from now on whenever you rebuild your system.

Then [add the applet to your panel](../README.md#add-it-to-your-panel).

## Updating

1. Change the version at the end of the `cosmic-ext-nightlight.url` line to the
   new one.
2. Run `sudo nix flake update cosmic-ext-nightlight --flake /etc/nixos`.
3. Rebuild.

**Set up before 0.7.0?** Your line is called `cosmic-nightlight.url`. Change the
version there and run
`sudo nix flake update cosmic-nightlight --flake /etc/nixos` instead.

## Nightly build

It gets fixes first but can have bugs. Use `nightly` in place of the version in
the `cosmic-ext-nightlight.url` line.

To get the newest one, run
`sudo nix flake update cosmic-ext-nightlight --flake /etc/nixos` and rebuild.
