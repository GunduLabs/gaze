<!-- SPDX-FileCopyrightText: 2026 Gundu Labs -->
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Development

This page covers source builds, tests, packaging, and Flatpak workflows for contributors.

For pull request workflow, testing expectations, and safety notes, see [Contributing](/guide/contributing).

## Prerequisites

Gaze targets Linux platform APIs (V4L2, PAM, TPM2/tss2, polkit, GTK4/libadwaita, Flatpak,
SELinux) that do not exist on macOS or Windows, so none of this builds natively there.

There are three ways to get an environment, and they all end at the same `just` recipes. Take
whichever asks the least of you.

### Nix, the shortest path

```bash
nix develop
```

That is the entire setup. The shell has the Rust toolchain and every native dependency (OpenCV,
GStreamer, GTK4, ONNX Runtime, tpm2-tss) already wired up. See the [Nix & NixOS guide](/guide/nixos).

### Docker, if you are not on Linux

```bash
just docker build-rust
```

The container provides Linux dependencies for Rust builds, Flatpak builds, and Debian packages; the host needs `just` and Docker.
See [Building without a Linux host](#building-without-a-linux-host-docker).

### Distro packages

Install the tooling:

- Current stable Rust, via [rustup](https://rustup.rs). The locked GTK and GStreamer dependencies require Rust 1.92 or newer.
- [`just`](https://github.com/casey/just) 1.51+, the task runner everything below goes through
- [`cargo-audit`](https://github.com/RustSec/rustsec/tree/main/cargo-audit), for `just audit`
- [`nfpm`](https://nfpm.goreleaser.com), only for `just package`
- [`flatpak-builder`](https://github.com/flatpak/flatpak-builder), only for `just build-flatpak`

CI uses stable Rust and pins `just` in `.github/workflows/ci.yml`. Prepare the
Rust tools for the required checks:

```bash
rustup update stable
rustup default stable
rustup component add rustfmt clippy
cargo install just --locked
cargo install cargo-audit --locked
```

Then install the system libraries. Runtime packages alone do not provide the
headers and pkg-config files needed by `just lint` and `just test`:

::: code-group

```bash [Debian/Ubuntu]
sudo apt update
sudo apt install build-essential pkg-config clang libclang-dev \
  libopencv-dev libv4l-dev libpam0g-dev libtss2-dev libssl-dev \
  libgtk-4-dev libadwaita-1-dev \
  libcairo2-dev libglib2.0-dev libgdk-pixbuf-2.0-dev \
  libpango1.0-dev libgraphene-1.0-dev \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-pipewire \
  gettext unzip \
  flatpak flatpak-builder elfutils
```

```bash [Fedora/RHEL]
sudo dnf install @development-tools pkg-config clang clang-devel \
  opencv-devel libv4l-devel pam-devel tpm2-tss-devel openssl-devel \
  gtk4-devel libadwaita-devel \
  gstreamer1-devel gstreamer1-plugins-base-devel \
  gstreamer1-plugins-base gstreamer1-plugins-good pipewire-gstreamer \
  checkpolicy policycoreutils \
  gettext unzip \
  flatpak flatpak-builder elfutils
```

```bash [openSUSE Tumbleweed]
sudo zypper install --no-recommends \
  clang clang-devel opencv-devel libv4l-devel pam-devel tpm2-0-tss-devel \
  libopenssl-devel gtk4-devel libadwaita-devel \
  gstreamer-devel gstreamer-plugins-base-devel \
  gstreamer-plugins-base gstreamer-plugins-good gstreamer-plugin-pipewire \
  checkpolicy policycoreutils pkgconf-pkg-config envsubst gettext-tools gcc gcc-c++ unzip \
  flatpak flatpak-builder elfutils
```

```bash [Arch Linux / Manjaro]
sudo pacman -S base-devel pkgconf clang llvm \
  opencv v4l-utils pam tpm2-tss openssl \
  gtk4 libadwaita \
  gstreamer gst-plugins-base gst-plugins-good gst-plugin-pipewire \
  gettext unzip \
  flatpak flatpak-builder elfutils
```

:::

`libtss2-dev`/`tpm2-tss-devel`/`tpm2-tss`/`tpm2-0-tss-devel` and `libssl-dev`/`openssl-devel`/`openssl`/`libopenssl-devel` back the
`tss-esapi` and `openssl-sys` crates (the daemon seals the face-template key to the TPM);
`gettext`/`gettext-tools`/`envsubst` provide `envsubst` and `msgfmt`, which the `package` recipe below needs;
`unzip` unpacks the pinned ONNX Runtime from Microsoft's NuGet package.

### Additional dependencies for package builds

`just package` also builds the Plasma 6 System Settings page by default, which needs CMake,
Extra CMake Modules, Qt 6 Core/DBus/Quick, and KDE Frameworks 6 CoreAddons/I18n/KCMUtils/Kirigami.
Install these development packages in addition to the libraries above:

::: code-group

```bash [Debian/Ubuntu (except Ubuntu 24.04)]
sudo apt install cmake extra-cmake-modules qt6-base-dev qt6-declarative-dev \
  libkf6coreaddons-dev libkf6i18n-dev libkf6kcmutils-dev libkirigami-dev
```

```bash [Fedora/RHEL]
sudo dnf install cmake extra-cmake-modules qt6-qtbase-devel qt6-qtdeclarative-devel \
  kf6-kcoreaddons-devel kf6-ki18n-devel kf6-kcmutils-devel kf6-kirigami-devel
```

```bash [openSUSE Tumbleweed]
sudo zypper install --no-recommends cmake kf6-extra-cmake-modules \
  qt6-base-devel qt6-declarative-devel kf6-kcoreaddons-devel kf6-ki18n-devel \
  kf6-kcmutils-devel kf6-kirigami-devel
```

```bash [Arch Linux / Manjaro]
sudo pacman -S cmake extra-cmake-modules qt6-base qt6-declarative \
  kcoreaddons ki18n kcmutils kirigami
```

:::

Ubuntu 24.04 does not have these Plasma 6 build dependencies in the release environment.
For a `deb` package there, set `GAZE_KCM=legacy` to stage the older System Settings entry;
that mode is also available for Arch packages. RPM packages always build the Plasma 6 page.
The Nix development shell is set up for Rust builds and checks, not this packaging toolchain;
use the Docker workflow below or install the distribution-specific dependencies above.

Both OpenCV 4 and 5 work. On distros that ship OpenCV 5 (such as Arch Linux),
the `just` recipes automatically point the `opencv` crate at the `opencv5`
pkg-config name; when running `cargo` directly, set
`OPENCV_PKGCONFIG_NAME=opencv5` yourself.

The published Arch packages link OpenCV statically, because Arch-compatible distributions
carry different OpenCV versions at the same time. To build them the same way, set
`GAZE_OPENCV=static`, which needs cmake and zlib:

```bash
GAZE_OPENCV=static just package archlinux
```

This builds the `core` and `imgproc` modules of the OpenCV release pinned in
`scripts/build-opencv.sh` into `target/opencv-static` (or `OPENCV_CACHE_DIR`). Changing
`opencv_version` in the Justfile means adding that release's SHA256 to the script. OpenCV
security fixes reach these packages only through a Gaze release. The default,
`GAZE_OPENCV=system`, links the distribution's library, and Arch packages built that way
depend on that exact OpenCV minor version. Other package formats support only `system`.

Only `gaze-gui` needs gtk4 and libadwaita (`libgtk-4-dev`/`gtk4-devel`/`gtk4`,
`libadwaita-1-dev`/`libadwaita-devel`/`libadwaita`, and on Debian/Ubuntu the
cairo, glib, gdk-pixbuf, pango, and graphene headers listed with them). For a
TUI-only checkout, set `GAZE_GUI=0` (also `false`, `no`, or `off`) and skip
those packages: `build-rust`, `test`, and `lint` then
leave `gaze-gui` out, and `dev-link-system` skips the binary it never built.
The daemon, the `gaze` TUI, the CLI, and the PAM modules are unaffected. Like
`OPENCV_PKGCONFIG_NAME`, this only covers those `just` recipes: a bare `cargo
build`/`cargo test` still builds every workspace member, and the packaging paths
(`package`, `build-flatpak`, and the spec `srpm` feeds) always include the GUI,
so building packages still needs the GUI dependencies installed.

## Setup

```bash
git clone https://github.com/gundulabs/gaze
cd gaze
just setup-hooks
just build-rust
just test
```

That is a full working checkout. `just --list` shows every other recipe.

Git hooks are local to each clone. `just setup-hooks` points Git at the tracked hook scripts so pre-commit checks stay up to date when the repo changes. CI still runs the same required checks for pushes and pull requests.

## Workspace layout

Rust packages live under `crates/`; desktop integration source lives under
`integrations/`. Package definitions and installed system configuration live under
`packaging/`. Run build, test, and packaging commands from the repository root.

- `crates/gazed`: the `gazed` daemon, ML pipeline, and user database.
- `crates/gaze-cli`: the `gaze` CLI binary. It lives in its own crate so the client binary does not statically link ONNX Runtime (see warning below).
- `crates/gaze-core`: shared config/DBus/IR library. Deliberately light: no OpenCV, GStreamer, or ONNX Runtime, so the PAM modules can depend on it.
- `crates/gaze-security`: TPM sealing and the GNOME Keyring credential store. Links tpm2-tss plus pure-Rust crypto (`aes-gcm`, `sha2`) and nothing heavier, so `pam-gaze` can depend on it.
- `crates/gaze-vision`: camera capture, face detection, and inference. Detection sits behind the `detection` cargo feature. The workspace dependency turns default features off, so the CLI and GUI get camera support alone and only `gazed` enables `detection`.
- `crates/pam-gaze`: `cdylib` PAM module. Depends on `gaze-core` and `gaze-security` for TPM keyring unsealing, never `gaze-vision`; `just check-pam-link` enforces its library allowlist (see warning below).
- `pam_gaze_grosshack.so`: deprecated compatibility name. Every package installs it as a symlink to `pam_gaze.so`, which forces `PamMode::Simultaneous` and prints a deprecation notice when loaded under that name, so legacy PAM lines keep working. It is slated for removal; new work belongs in `pam-gaze`.
- `crates/gaze-gui`: GTK4/libadwaita app. Desktop integrations in `integrations/` are packaged separately.

## Build and test rust components

```bash
just build-rust
just test
just lint
just fmt-check
just audit             # check dependencies for known CVEs
just check-pam-link    # check the PAM modules' shared-library footprint
just lint-shell        # shellcheck the installer, scriptlets and scripts
just lint-reuse        # check every file's copyright and license (REUSE)
just fmt               # apply formatting (fmt-check only checks)
```

The standard daemon includes both Intel OpenVINO and AMD Vitis AI adapters and
loads ONNX Runtime dynamically at startup. `just build-rust` stages the pinned CPU
runtime and its notices beside `gazed`; package builds install it under `/usr/lib/gaze`.

Register vendor runtimes as described in [Hardware Acceleration](/guide/acceleration). To test a custom
SDK without installing it, set `ORT_DYLIB_PATH` to its complete ONNX Runtime library
and start the daemon with that SDK's `LD_LIBRARY_PATH`. Keep system-service libraries
outside `/home` and `/root`, which `gazed.service` hides.

::: warning Keep the `api-21` feature on the `ort` dependency
`gazed` and `gaze-vision` depend on `ort` with `default-features = false` and
`api-21`, which pins the ONNX Runtime C API version the binaries ask for. `ort`
defaults to the newest API its release targets, and a runtime older than that
makes ONNX Runtime hand back a null API pointer, which `ort` turns into a panic
during process teardown and a core dump. A runtime supplied from outside
the pinned download (Nix, `ORT_DYLIB_PATH`, or a vendor SDK) can be as old as
ONNX Runtime 1.21, so an `ort` upgrade must keep the `api-21` feature rather than
inherit the new default. `gazed` also checks the loaded runtime before touching
`ort`, and `gaze-vision`'s `inference::` tests fail against a runtime that is too
old.

`api-21` is also the newest API level Gaze can ask for safely. From `api-22` on,
`ort`'s session builder sets an automatic execution-provider selection policy on
every session, which makes ONNX Runtime pick execution providers from the
platform's hardware device list instead of installing the built-in CPU provider.
ONNX Runtime 1.22 has no device discovery on Linux, so that list is empty and the
selection code dereferences it unchecked and aborts the process, even though Gaze
only ever asked for CPU inference. Gaze uses nothing that needs API 22 or newer,
so staying on `api-21` keeps session creation on the path that installs the CPU
provider directly.
:::

`just lint` compiles both vendor adapters and `just test` exercises configuration,
hardware discovery, runtime/API validation, and CPU fallback without NPU hardware.
`just test-openvino` reruns the inference tests, including the ignored OpenVINO session test,
against Intel's onnxruntime-openvino runtime, which it downloads and verifies against a pinned
SHA256 (x86_64 only; CI runs it in the test job). Actual NPU execution,
model operator coverage, driver compatibility, and recognition/liveness precision need
[hardware validation](/guide/acceleration#hardware-validation) on both vendors.

::: warning Build with `just build-rust`, not `cargo build --workspace`
`just build-rust` builds the daemon and the clients in separate cargo invocations so feature unification cannot link ONNX Runtime into the CLI, GUI, or PAM modules. This keeps inference code out of the clients and PAM modules; the daemon checks CPU support before loading ONNX Runtime.
:::

::: warning Never give the PAM modules a `gaze-vision` dependency
`pam_gaze.so` is dlopened into every process that authenticates through
`common-auth`, including network services such as `sshd` and `dovecot`. Linking
the vision stack there pulls in OpenCV, which pulls in OpenBLAS, whose ELF
constructor reserves per-thread buffers sized for every core. Services that cap
address space then abort on load, which has broken IMAP authentication before.
A crate boundary, not a
cargo feature, is what keeps this out, because features unify across packages
built in one `cargo build` invocation. `just check-pam-link` verifies the built
modules link libpam, and otherwise only basic system libraries and, for the main
PAM module, the TPM libraries needed for keyring unsealing. It runs as part of `just build-rust` and
every package build.
:::

## Run a locally-built daemon

The daemon takes no CLI arguments; paths are compiled in:

- Config: `/etc/gaze/config.toml`
- User templates: `/var/lib/gaze/users`
- Models: `/var/cache/gaze`

It also owns `com.gundulabs.Gaze` on the **system** DBus bus, which requires root. You cannot run a second daemon as your user.

**Option A: link your build over the installed files** (easier for repeated iteration):

This overlays your checkout onto an *existing* package install; it does not install the
package itself. If you've never installed Gaze on this machine, build and install a package
once first (`just package rpm` and `sudo <package manager> install dist/packages/gaze-*.rpm`,
or the `deb`/`archlinux` equivalent); `dev-link-system` fails fast with a pointer back here if
`gazed.service` isn't installed yet.

```bash
just build-rust
just dev-link-system    # runs scripts/dev-link-system.sh under sudo itself
```

`dev-link-system` (`scripts/dev-link-system.sh enable`) does more than swap binaries:

- Links `/usr/bin/gazed`, `/usr/bin/gaze`, the PAM modules, the polkit policy, and the GNOME
  extension (system-wide and current-user) over the package-installed files. `/usr/bin/gaze-gui`
  is linked too when the build produced it, and skipped after a `GAZE_GUI=0` build.
- Adds a `pam_gaze.so` line to `/etc/pam.d/sudo` if one isn't already there.
- Installs a systemd drop-in for `gazed` that clears `InaccessiblePaths=/home /root` so the
  packaged unit can execute a binary linked from your checkout, then restarts `gazed`.
- If a TPM is present, turns on `[storage] encrypt_templates` and seals a key to it (set
  `GAZE_DEV_TPM=0` to skip this).

`just dev-unlink-system` reverses all of the above from backup, including the PAM line and
the encryption setting. `just dev-link-status` shows what is currently linked, the TPM/encryption
state, and how many templates on disk are encrypted.

**Option B: run the daemon in the foreground**:

```bash
sudo systemctl stop gazed
just build-rust
sudo RUST_LOG=debug ./target/release/gazed
```

`RUST_LOG` accepts standard `tracing` filters (`info`, `debug`, `gaze=trace`, etc.). Ctrl-C to stop, then `sudo systemctl start gazed` when you're done to restore the system daemon.

If you've never installed Gaze on this machine, you also need the DBus policy and a config file in place before the daemon can claim its name or load. The simplest way is to install the package once, then iterate on the binary:

```bash
sudo install -Dm644 packaging/config/com.gundulabs.Gaze.conf \
  /etc/dbus-1/system.d/com.gundulabs.Gaze.conf
sudo install -Dm644 packaging/config/config.toml /etc/gaze/config.toml
sudo systemctl reload dbus
```

The CLI and GUI need no special setup; they talk to whichever `gazed` currently owns the bus name:

```bash
./target/release/gaze list-faces
./target/release/gaze test
./target/release/gaze-gui
```

## Iterating on the PAM module

`pam-gaze` builds as a `cdylib`. After `just build-rust` you'll have:

- `target/release/libpam_gaze.so`

`just build-rust` also runs `just check-pam-link` over it, which fails the build
if the module does not link `libpam.so.0`, or links anything beyond that, libc,
libgcc, libm, the dynamic loader, and the keyring's `libtss2-esys.so.0`, `libtss2-mu.so.0`, and `libtss2-tctildr.so.0`.
The TPM exception applies only to `libpam_gaze.so`, not the compatibility shim.

To exercise them through real PAM, copy into the system PAM library directory (path is distro-specific):

```bash
# Debian/Ubuntu up to 25.10
sudo cp target/release/libpam_gaze.so /lib/x86_64-linux-gnu/security/pam_gaze.so

# Ubuntu 26.04+ (libpam looks in /usr/lib/security)
sudo cp target/release/libpam_gaze.so /usr/lib/security/pam_gaze.so

# Fedora/RHEL
sudo cp target/release/libpam_gaze.so /lib64/security/pam_gaze.so

# Arch
sudo cp target/release/libpam_gaze.so /usr/lib/security/pam_gaze.so
```

::: warning Don't lock yourself out
Before touching PAM files, **keep a second terminal open with an active root shell** (`sudo -s`). If the module crashes or misbehaves, you can revert from that shell. Test against a non-critical service first (e.g. add a line to `/etc/pam.d/su` or a custom service), not `system-auth` or `sudo`.
:::

Quickest end-to-end test once the `.so` is in place:

```bash
sudo -k   # invalidate cached sudo credentials
sudo -v   # force a fresh PAM prompt
```

## Iterating on the GNOME extension

The extension source lives in `integrations/gnome-shell/`. To run it from the tree without packaging:

```bash
mkdir -p ~/.local/share/gnome-shell/extensions
ln -sfn "$PWD/integrations/gnome-shell" \
  ~/.local/share/gnome-shell/extensions/gaze@gundulabs.com

# compile the gsettings schema once
glib-compile-schemas ~/.local/share/gnome-shell/extensions/gaze@gundulabs.com/schemas

# on Xorg: Alt+F2 then `r`. On Wayland: log out and back in.
gnome-extensions enable gaze@gundulabs.com
gsettings set org.gnome.shell.extensions.gaze enable-face-authentication true
```

Watch shell logs while you iterate:

```bash
journalctl -f /usr/bin/gnome-shell
```

For the unlock-dialog session mode (lock screen), changes only take effect after a fresh lock, not a shell reload.

## Testing GNOME Shell compatibility

With Node.js 22 or newer, run:

```bash
node scripts/test-gnome.mjs
```

This downloads the GNOME Shell 45.0 through 51.0 authentication source and runs
it with the Gaze extension. The tests cover face startup and eligibility,
confirmation by keyboard and button, password fallback, cancellation, stale
D-Bus replies, GNOME 51 retry modes, Polkit session handlers, and removal of
extension hooks. CI runs the same command. To use downloaded sources without
network access, pass a directory containing `45.0/js/` through `51.0/js/` from
those releases.

The harness simulates native widgets, GObject signals, and D-Bus. Test actual
GDM login, lock screen unlock, and Polkit prompts in a GNOME desktop session
before treating a new Shell release as fully verified.

## Iterating on the Cinnamon extension

The extension source lives in `integrations/cinnamon/`. Cinnamon reads its settings
schema from the extension directory, so no `glib-compile-schemas` step is needed:

```bash
mkdir -p ~/.local/share/cinnamon/extensions
ln -sfn "$PWD/integrations/cinnamon" \
  ~/.local/share/cinnamon/extensions/gaze@gundulabs.com
```

Reload Cinnamon with `Alt + F2`, `r`, Enter, then enable it from
**System Settings → Extensions**. Watch its logs with:

```bash
journalctl -f /usr/bin/cinnamon
```

`just dev-link-system` also links this extension system-wide and for the
invoking user when `/usr/share/cinnamon` exists, so an installed checkout picks
it up without the symlink above.

## Building the docs

The site is VitePress, driven through `bun`:

```bash
just build-docs        # bun install && bun run docs:build
bun run docs:dev       # live preview at http://localhost:5173
```

`scripts/prepare-docs.sh` runs first in both cases and stages the archived
versions under `docs/archive/`. Edit `docs/src/`; never edit generated output
under `docs/.vitepress/dist`.

## Checking the KDE lock screen without Plasma

`just kde-harness` drives a PAM service exactly the way KScreenLocker's greeter
drives its noninteractive biometric slot: it renders error messages, discards
info messages, and fails loudly if the module issues a prompt (which would hang
the real greeter for the rest of the lock). Pass a service and a round count to
emulate re-arming after a wrong password:

```bash
just kde-harness kde-fingerprint 2
```

## Testing KDE PAM compatibility

With Node.js 22.15 or newer, run:

```bash
node scripts/test-kde.mjs
```

This downloads the KDE lock screen and login greeter PAM stacks that each
supported distribution ships (kscreenlocker, sddm, plasma-login-manager, and
the base stacks they include) and runs `gaze-kde-pam` against them. Fedora runs
twice, with the default authselect profile and with `with-fingerprint
with-faillock`. The tests evaluate the edited stacks with Linux-PAM's dispatch
rules and cover face unlock, account lockout and nologin gates, non-matches that
must not count as failed logins, fingerprint readers keeping their own slot,
password fallback at the login greeter, and byte-for-byte restoration on
disable. CI runs the same command. To use downloaded sources without network
access, pass a directory with one folder per target (such as `arch` or
`fedora-44`) holding the files the script would otherwise download.

PAM modules are simulated. Unlock an actual Plasma session, or use
`just kde-harness`, before treating a distribution release as fully verified.

## Testing Cinnamon compatibility

With Node.js 22 or newer, run:

```bash
node scripts/test-cinnamon.mjs
```

This downloads Cinnamon's Polkit agent from 6.2, 6.4, 6.6 and the 6.8
development series, plus the 6.8 lock screen unlock dialog, and runs them with
the Gaze extension. Releases before 6.2 have no Cinnamon Polkit agent, so there
the tests only check D-Bus registration and a clean disable. The tests cover
confirmation by keyboard and button, password prompts and fallback, camera
hints, error messages, Polkit retries, lock screen retry modes, and restoring
every upstream method on disable. CI runs the same command. To use downloaded
sources without network access, pass a directory with one folder per Cinnamon
tag (such as `6.6.9`) holding the files the script would otherwise download.

Widgets, signals and D-Bus are simulated. Unlock an actual Cinnamon session and
approve a Polkit prompt before treating a release as fully verified.

## Packaging

```bash
just package <deb | rpm | archlinux>
```

Package output:

- `dist/packages/`

## Flatpak build

The build recipe adds the Flathub remote and installs or updates the GNOME runtime/SDK
and Rust/LLVM extensions declared by the manifest, so their versions have a single source
of truth. Build with:

```bash
just build-flatpak
```

This runs a `[private]` prep recipe first (`prepare-flatpak-vendor`), so the first run needs
network access even though the sandboxed build itself is `--offline`:
`cargo vendor --locked --versioned-dirs` populates `.flatpak-cache/cargo` from crates.io.

It is cached under `.flatpak-cache/` (removed by `just clean`), so only the first build
per checkout pays the network/OpenCV-from-source cost; expect that first build to take a
while, since OpenCV compiles from source inside the sandbox.

Output bundle:

- `dist/packages/com.gundulabs.Gaze-<arch>.flatpak` (e.g. `com.gundulabs.Gaze-x86_64.flatpak`)
- `dist/packages/com.gundulabs.Gaze.flatpakref` and `.flatpakrepo` (only meaningful once published to a real repo; fine to ignore for local builds)

Set `FLATPAK_GPG_SIGN=<key-id>` to sign the repo/bundle; leave it unset for local builds.

## Building without a Linux host (Docker)

`just docker <target>` runs a target inside the Ubuntu build environment defined in
`packaging/docker/Dockerfile.build`. Use it on macOS or Windows for Rust builds,
Flatpak builds, and Debian packaging, with no local Rust/OpenCV/Flatpak setup:

RPM packaging requires a Fedora or openSUSE environment with an RPM package database
for dependency resolution. Build Arch packages in an Arch environment with the libraries
that the target system provides. The Ubuntu image does not include Bun for `build-docs`;
follow [Building the docs](#building-the-docs) on the host.

```bash
just docker build-rust
just docker build-flatpak
just docker package deb
```

Requirements on the host:

- `just` and Docker (or a Docker-compatible runtime; Colima works on macOS). `just` runs on the host to invoke the Docker recipe.
- The container runs `--privileged`, which `flatpak-builder`'s ostree backend needs.

Notes:

- `just docker-image` builds (and caches) the build image; `just docker <target>` builds it
  automatically on first use.
- Cargo registry, build target, and Flatpak state persist in named Docker volumes across
  runs, so repeat builds don't re-download crates or the GNOME SDK.
- For `build-flatpak`, the recipe installs the manifest's GNOME/Rust/LLVM dependencies into
  a volume the first time the target runs.
- If your checkout lives on a sshfs-backed mount (e.g. a Colima VM on an external/network
  drive), Flatpak's ostree repo can't live on that mount. The wrapper already redirects
  `flatpak-builder`'s state/build/repo dirs to an in-VM Docker volume, so this works out of
  the box. Don't override `FLATPAK_STATE_DIR`/`FLATPAK_BUILD_DIR`/`FLATPAK_REPO_DIR` back
  onto the bind mount.
- Artifacts land in `dist/` on the host same as a native build, re-owned to your host
  user/group when the container runs as root (native Docker); on uid-mapping backends like
  Colima's sshfs, files already belong to you and are left alone.

### Arch and Omarchy repository snapshots

On x86_64 Linux, build Arch packages in an Arch container:

```bash
just arch build-rust
VERSION=0.5.2 just arch package archlinux
```

The image defaults to the current Arch mirror. Omarchy stable can carry an older
OpenCV than current Arch and the AUR binary packages. Select its mirror for every
build and check against that snapshot instead:

```bash
export GAZE_ARCH_MIRROR=https://stable-mirror.omarchy.org
export GAZE_CONTAINER_ENGINE=podman # optional; defaults to docker
just arch build-rust
just arch test
VERSION=0.5.2 just arch package archlinux
```

Use the version of the source you checked out. `just arch` builds the environment
automatically and runs the same recipes as a native build. It passes `GAZE_GUI`,
`GAZE_KCM`, `ORT_VERSION`, `VERSION`, `PACKAGE_RELEASE`, `CARGO_BUILD_JOBS` and
`RUSTFLAGS` through to the container. The container needs no privileged access, camera,
host D-Bus or PAM mounts, and it runs with SELinux labelling disabled so the checkout
does not need relabelling. Like the release packages, it builds the Plasma 6 settings
page; set `GAZE_KCM=legacy` for the System Settings entry that opens `gaze-gui`. The
image is currently x86_64 only, and `just arch` rejects any other `ARCH`. An ARM build
needs a native ARM base image, repositories and ONNX Runtime, rather than overriding
the package architecture.

Artifacts land in `dist/` re-owned to your host user. Under rootless Podman or rootless
Docker, including a `docker` command provided by podman-docker, container root already
is your user, so files are left as they are.

The container synchronizes its whole package set to the selected mirror, including
downgrades when the snapshot predates the base image. Each mirror gets its own image
(`GAZE_ARCH_IMAGE` overrides the tag), and the package sync is cached. `just arch`
warns when that sync is more than a week old; run `just arch-refresh` to re-sync with
the mirror. Cargo target volumes are separate for each image and from Ubuntu builds,
so a refreshed image starts a fresh target cache. `just arch-refresh` removes the image
and target volume it replaces, and `just arch-clean` removes target volumes that no
current Arch image uses. Packages land in `dist/packages`; use a separate checkout or
move those artifacts before switching mirrors.

Packaging keeps the OpenCV version bounds derived from the linked binaries. A build
against 5.0 must continue to require `opencv>=5.0` and `opencv<5.1`; removing the cap
or symlinking the 5.1 library to the 5.0 name does not make it compatible. Rebuild
again when the target snapshot crosses that ABI boundary. Test the package install
and password fallback in a disposable system before replacing a live login setup.
The raw Arch release package names also differ from the AUR wrappers; see
[Gaze disappears after an AUR helper upgrade](/guide/troubleshooting#gaze-disappears-after-an-aur-helper-upgrade-arch-linux)
before installing locally built packages on a system managed by an AUR helper.

## Cleaning build artifacts

```bash
just clean
```
