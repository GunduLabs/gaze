# SPDX-FileCopyrightText: 2026 Gundu Labs
# SPDX-License-Identifier: GPL-3.0-or-later

{
  description = "Gaze - Facial authentication for Linux";

  nixConfig = {
    extra-substituters = [ "https://packages.gundulabs.com/nix" ];
    extra-trusted-public-keys = [
      "packages.gundulabs.com-1:uY5WonaqWCfZZgW0ICD5iCOKYykuy/8uwKko9g2z0AQ="
    ];
  };

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      overlays.default = final: prev: {
        gaze = final.callPackage ./packaging/nix/gaze.nix { };
        gaze-gui = final.callPackage ./packaging/nix/gui.nix { };
        gaze-gnome-extension = final.callPackage ./packaging/nix/gnome-extension.nix { };
        gaze-cinnamon-extension = final.callPackage ./packaging/nix/cinnamon-extension.nix { };
        gaze-kcm = final.callPackage ./packaging/nix/kcm.nix { };
      };

      packages = forAllSystems (pkgs: rec {
        gaze = pkgs.callPackage ./packaging/nix/gaze.nix { };
        gaze-gui = pkgs.callPackage ./packaging/nix/gui.nix { };
        gaze-gnome-extension = pkgs.callPackage ./packaging/nix/gnome-extension.nix { };
        gaze-cinnamon-extension = pkgs.callPackage ./packaging/nix/cinnamon-extension.nix { };
        gaze-kcm = pkgs.callPackage ./packaging/nix/kcm.nix { };
        default = gaze;
      });

      nixosModules = rec {
        gaze =
          { pkgs, lib, ... }:
          let
            packages = self.packages.${pkgs.stdenv.hostPlatform.system};
          in
          {
            imports = [ ./packaging/nix/nixos-module.nix ];
            services.gaze = {
              package = lib.mkDefault packages.gaze;
              gui.package = lib.mkDefault packages.gaze-gui;
              gnome.extensionPackage = lib.mkDefault packages.gaze-gnome-extension;
              kde.settingsPackage = lib.mkDefault packages.gaze-kcm;
            };
          };
        default = gaze;
      };

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [
            self.packages.${pkgs.stdenv.hostPlatform.system}.gaze
            self.packages.${pkgs.stdenv.hostPlatform.system}.gaze-gui
          ];
          packages = with pkgs; [
            cargo
            rustc
            clippy
            rustfmt
            rust-analyzer
            just
            unzip
          ];
          env = {
            GAZE_CPU_ORT_PATH = "${pkgs.lib.getLib pkgs.onnxruntime}/lib/libonnxruntime.so";
          };
        };
      });

      checks = forAllSystems (pkgs: {
        inherit (self.packages.${pkgs.stdenv.hostPlatform.system})
          gaze
          gaze-gui
          gaze-gnome-extension
          gaze-kcm
          ;
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
