# SPDX-FileCopyrightText: 2026 Gundu Labs
# SPDX-License-Identifier: GPL-3.0-or-later

# Mirrors the System Settings page in packaging/nfpm/kde.yaml.
# The PAM services live in the NixOS module, so gaze-kde-pam is not shipped.
{
  lib,
  stdenv,
  cmake,
  kdePackages,
}:

stdenv.mkDerivation {
  pname = "gaze-kcm";
  version = (builtins.fromTOML (builtins.readFile ../../Cargo.toml)).workspace.package.version;

  src = lib.fileset.toSource {
    root = ../..;
    fileset = lib.fileset.unions [
      ../../integrations/kde/kcm
      ../../packaging/gui/com.gundulabs.Gaze.svg
    ];
  };

  cmakeDir = "../integrations/kde/kcm";

  nativeBuildInputs = [
    cmake
    kdePackages.extra-cmake-modules
  ];

  buildInputs = with kdePackages; [
    qtbase
    qtdeclarative
    kcoreaddons
    ki18n
    kcmutils
    kirigami
  ];

  # A plugin that System Settings loads; there is no executable to wrap.
  dontWrapQtApps = true;

  meta = {
    description = "KDE Plasma System Settings page for Gaze";
    homepage = "https://gaze.gundulabs.com";
    license = lib.licenses.gpl3Plus;
    platforms = lib.platforms.linux;
  };
}
