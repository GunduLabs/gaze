<!-- SPDX-FileCopyrightText: 2026 Gundu Labs -->
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Configuration

Gaze is configured with `/etc/gaze/config.toml`. For first-time setup, run `gaze setup`; configuration tuning is optional.

`gaze config` opens a section menu. Edit only the sections you need, then choose **Review and save**. You can revisit sections or discard the draft. Failed saves leave the draft available for correction. In the GUI, **Everyday** contains camera and lock-screen settings; **Advanced** contains hardware and numerical tuning. GUI changes save automatically after unlocking.

Changing the recognition model, including Medium → High security, requires re-enrollment of existing profiles. Existing captures remain on disk but cannot match with the new model. Use `gaze refine-face default` or **Improve this face**, then test.

Acceleration changes may need `sudo systemctl restart gazed` to load the selected vendor runtime. Verify the effective provider with `gaze doctor --benchmark`; a saved preference can still use CPU fallback.

The defaults work for many setups. Common adjustments include choosing a camera
source or changing the security level.

GUI and `gaze config` changes are applied live after validation and model preparation.
A successful update cancels active capture and waits for its threads to stop before
publishing the new settings and models. Failed preparation leaves the current run alone.
Manual file edits, including `[duress]`, take effect after `sudo systemctl restart gazed`.
If the edited file is not valid, `gazed` logs the error and stays stopped until you fix it
and run that command again; password login keeps working.
The running daemon keeps its applied configuration if the file is edited or removed.
Until you restart it, the GUI and `gaze config` refuse to save, so they cannot
overwrite your edits with the settings the daemon is still running.

::: tip Editing config requires admin privileges
The daemon requires authorization before saving changes. `gaze config` prompts
for your password through PolicyKit, while `gaze config --show` is read-only and
needs no privileges. The GUI asks for authorization through PolicyKit and uses
your desktop's password dialog, so make sure the `polkit` package is installed.
:::

## Default config

```toml
[inference]
execution_provider = "cpu"
device = "cpu"

[security]
level = "medium"

[cameras]
rgb = "primary"
# ir = "/dev/video2"        # optional infrared camera (direct /dev/video* node or usb:VVVV:PPPP)
# emitter_enabled = false   # drive the IR emitter (requires ir)
# ir_frame_width = 340      # force the IR resolution; set with ir_frame_height (requires ir)
# ir_frame_height = 340
# parallel_capture = "auto"  # "never", "auto", or "always" (requires ir)
dark_luma_threshold = 20
auto_rotate = true          # turn frames upright on 2-in-1s in tablet mode

[auth]
abort_if_ssh = true
abort_if_lid_closed = true
abort_before_first_resume = false
require_confirmation_lock_screen = false
require_confirmation_elevation = true
require_attention = false
prewarm_ir_on_resume = false
resume_grace_ms = 0
start_delay_ms = 0
start_delay_scope = "screen_lock"

[enrollment]
max_templates = 2
min_face_size_ratio = 0.25

[liveness]
enabled = true
threshold = 0.8
max_seconds = 2.0

[storage]
encrypt_templates = true
unlock_kwallet = false # optional TPM-backed KDE wallet unlock
unlock_gnome_keyring = false

[duress]
enabled = false
closed_threshold = 0.9
hold_ms = 600
```

## Upgrades

Package upgrades never overwrite an edited `/etc/gaze/config.toml`. If the
packaged default changed, the new template is saved alongside it as
`config.toml.rpmnew` (RPM) or `config.toml.pacnew` (Arch); on Debian/Ubuntu,
dpkg keeps your file and asks before replacing it. Any option missing from
your config uses its built-in default, so you don't need to merge new options
after upgrading.

## Select the inference device

Gaze always loads its `.onnx` models through ONNX Runtime. Cached models are
checksum-verified; corrupt files trigger a fresh download, and replacements are
published atomically after verification.

RGB and IR use separate detector sessions. RGB detector, recognizer, and
liveness sessions are loaded only when an RGB camera is configured, and IR
detector and recognizer sessions only when an IR camera is configured. All
ONNX Runtime sessions share one thread pool of up to four intra-op threads,
with sequential graph execution and no thread-pool spinning; accelerator
providers may manage additional threads of their own.

The default uses the ONNX Runtime CPU execution provider:

```toml
[inference]
execution_provider = "cpu"
device = "cpu"
```

Standard builds also support Intel OpenVINO and AMD Ryzen AI. To use either one,
install its drivers and runtime as described in the
[hardware acceleration guide](/guide/acceleration), then select automatic NPU
acceleration:

```toml
[inference]
execution_provider = "auto"
device = "npu"
```

| Provider | Devices | Behavior |
| --- | --- | --- |
| `cpu` | `cpu` | Bundled ONNX Runtime CPU inference (default) |
| `auto` | `npu` | Select Intel (`intel_vpu`) or AMD (`amdxdna`, except [XDNA 1](/guide/acceleration#phoenix-and-hawk-point-xdna-1)) from the bound NPU driver |
| `openvino` | `cpu`, `gpu`, `npu` | Use the installed Intel OpenVINO runtime |
| `vitis` | `npu` | Use the installed AMD Ryzen AI/Vitis AI runtime |

Restart `gazed` after installing a runtime or changing provider vendors. ONNX Runtime
is loaded once per daemon process. Changing an OpenVINO device within that runtime
can still reload models without restarting.

Missing libraries, unavailable drivers, model compilation failures, or failed startup
warmups produce a logged reason and a CPU session for the affected model. CPU graph
partitions may remain inside a successful accelerator session too; the provider label
alone does not prove that every operation ran on the NPU. `gaze doctor --benchmark`
reports each model's selected provider, timings, and any session fallback reason.

OpenVINO's NPU support targets Intel. AMD uses `vitis`, with the hardware and OS
restrictions documented by AMD. Neither provider makes an ordinary CPU or GPU an NPU.

## Change security level

`level` (under `[security]`) controls model choice and match strictness.

| Level | Detector | Recognizer | RGB / IR Threshold | Hybrid Policy | Notes |
|---|---|---|---|---|---|
| `low` | SCRFD-500M | MobileFaceNet | 0.30 | `or` | Fastest |
| `medium` | SCRFD-500M | MobileFaceNet | 0.40 | `fallback_on_dark` | Default |
| `high` | SCRFD-10G | ResNet50 | 0.50 | `fallback_on_dark` | More accurate |
| `maximum` | SCRFD-10G | ResNet50 | 0.60 | `and` | Most strict |

Practical guidance:

- `medium`: best starting point for most laptops
- `high`: use when false positives are unacceptable
- `low`: use on weaker hardware when speed is critical

A misspelled level is reported in the daemon log and by `gaze doctor`. Until you correct
it, Gaze keeps the `medium` models, so faces enrolled at `low` or `medium` still work, but
applies the `maximum` threshold and hybrid policy. Expect face login to fail more often
and fall back to your password. Faces enrolled at `high` or `maximum` do not match at all
until the level is fixed.

Templates only match the recognizer that enrolled them. After switching between
a MobileFaceNet level and a ResNet50 level, re-enroll your faces. Until you do,
those faces show 0 templates, `gaze list-faces` and the face list in the app mark
them as enrolled with a different model, and face login falls back to your password.
Switching back to the original recognizer makes the old templates usable again.

### Custom level

```toml
[security]
level = "custom"
detector = "accurate"   # "standard" or "accurate"
recognizer = "accurate" # "standard" or "accurate"
rgb_threshold = 0.55
ir_threshold = 0.45
hybrid_policy = "or"    # optional; default, or, fallback_on_dark, and
```

RGB and IR similarity thresholds are independent for the custom level. The legacy `threshold` key remains accepted and supplies both values when the spectrum-specific keys are absent.

### Hybrid combining policy

`hybrid_policy` (under `[security]`, only configurable when `level = "custom"`) controls how RGB and IR (infrared) authentication results are combined when templates are enrolled for both modes and both cameras are available.

Supported policies:
- `or`: auth succeeds if either RGB or IR matches.
- `fallback_on_dark`: requires both, unless RGB is too dark (below `dark_luma_threshold`) or finds no face for half a second, in which case only IR is required.
- `and`: auth succeeds only if both RGB and IR match.
- `default`: a synonym for `fallback_on_dark`. It does not resolve to the policy
  the table above lists for the active level.

To get the policy the table lists for a level, omit `hybrid_policy` entirely.
The key is only read when `level = "custom"`, and a custom level with the key
absent also resolves to `fallback_on_dark`.

Both `fallback_on_dark` and `default` relax the requirement to IR alone when RGB
was captured and measured as too dark, or when the RGB camera cannot be used,
for example because a video call already holds it. In that case Gaze logs the
camera error and keeps going with IR instead of falling back to your password.
`and` still fails, since it always needs both spectra.

RGB that finds no face at all for half a second counts as too dark too. Some cameras,
such as libcamera sources on Intel IPU6 laptops, raise their gain in a dark room
until the noise is brighter than `dark_luma_threshold`, so the frame never
measures as dark. If RGB sees a face that does not match, IR alone is still not
enough.

## Select a camera source

The default camera source is:

```toml
[cameras]
rgb = "primary"
```

`primary` selects the first color `/dev/video*` node. To use a specific PipeWire
camera, open `gaze config` or set `rgb` to a GStreamer source:

```toml
[cameras]
rgb = "pipewiresrc target-object=<pipewire-target>"
```

For authentication and enrollment, the privileged daemon captures the backing
kernel `/dev/video*` node directly with `v4l2src`; it never connects to a
user-session PipeWire socket. The authenticated user controls that socket and
every virtual camera it advertises, so trusting it could let injected frames
reach face authentication. Gaze resolves a pinned PipeWire target to its own
V4L2 node in the same way, and refuses sources without a kernel node, including
hand-written GStreamer pipelines. As a result, `primary` also works in greeters
and on plain TTYs without a PipeWire session.

Pinning `rgb` to the camera directly uses `v4l2src` straight away without
resolving a PipeWire target first. Prefer it when the machine has several
cameras and you want a specific one:

```toml
[cameras]
rgb = "usb:046d:085e"   # resolve the color node for this USB VID:PID
# rgb = "/dev/video0"    # or a fixed V4L2 node
```

`usb:VVVV:PPPP` (hex VID:PID) resolves to whatever `/dev/video*` node that
camera exposes right now, picking the color node when a single-function webcam
presents both a color and an IR node under the same id. Prefer it over a raw
`/dev/video*` path, which silently points at the wrong device if the cameras
get renumbered.

Gaze treats a node as infrared when every format it offers is greyscale. A few IR
sensors stream `NV12` instead, which looks like a colour format, so Gaze recognises
the ones it knows by USB id, currently the Dell UltraSharp WB7022 (`413c:c015`). Their
IR node then appears in the IR camera lists, and `primary` never picks it.

### Ordered RGB fallback

`rgb` also accepts an ordered list. For example, prefer a dock's USB webcam,
then use the built-in camera when the webcam is unplugged:

```toml
[cameras]
rgb = ["usb:046d:081b", "primary"]
```

Gaze tries each non-empty source in order until one opens, for authentication,
enrollment, and the GUI preview. A disconnected, busy, or otherwise unopenable
source is skipped. If none opens, capture fails; Gaze does not add an implicit
camera outside your list. The list is retried on each new capture, so docking
and undocking do not require editing the config or restarting `gazed`.

Fallback is only for opening the camera: dark frames, no face, a non-match, or a
liveness failure do not switch to another source. To move on when a camera sees
no face, use [multiple camera systems](#multiple-camera-systems). Existing single-string values
keep their behavior. An empty list (like `rgb = ""`) disables RGB; omitting the
key still defaults to `"primary"`.

Set the list in the config file or with
`gaze config set cameras.rgb '["usb:046d:081b", "primary"]'`. It refuses values that
name no camera source, but accepts a camera that is unplugged right now. The CLI wizard and
GUI settings preserve an existing list when changing unrelated settings;
selecting a different RGB camera replaces it with a single source. With
`parallel_capture = "auto"`, RGB and IR only run concurrently if every RGB
candidate is proven independent of the IR camera.

For lid-closed use, also set `abort_if_lid_closed = false` in `[auth]`; camera
fallback does not override that authentication policy. `primary` still means
the first color node, not necessarily the built-in camera; pin the fallback
explicitly if you need a particular device.

### Multiple camera systems

Convertible laptops such as the Surface Book have a front and a rear camera,
each with its own RGB and IR sensor. List the extra pairs as
`[[cameras.fallback]]` entries after the `[cameras]` keys:

```toml
[cameras]
rgb = "usb:045e:0990"   # front
ir = "/dev/video2"
emitter_enabled = true

[[cameras.fallback]]
rgb = "usb:045e:0991"   # rear
ir = "/dev/video6"
emitter_enabled = true
```

Authentication starts with the `[cameras]` pair. If it never sees a face, only
dark frames, or cannot be opened, Gaze releases it and tries the next entry, in
order. Once a camera system has seen a face, Gaze does not move on: a non-match,
a liveness failure, or a face that stays badly framed ends the attempt as before,
so a fallback never gives an impostor extra tries.

- Each entry sets its own `rgb` (a single source or an ordered list), `ir`,
  `emitter_enabled`, `ir_frame_width`/`ir_frame_height`, and
  `ir_source_marker`/`ir_source_driver`. None of these are copied from
  `[cameras]`, so a front RGB camera is never paired with a rear IR camera.
  Leave `rgb` out for an IR-only entry.
- `dark_luma_threshold`, `parallel_capture`, `auto_rotate`, and the nonphysical
  RGB opt-ins come from `[cameras]` and apply to every entry.
- An entry needs at least one of `rgb` or `ir`. Up to three entries are tried.
- Each entry adds up to 10 seconds before a scan gives up, and PAM, `gaze test`,
  and the GUI wait that much longer. A face found on the first pair is matched as
  quickly as before.

Different sensors can produce different images, especially in IR. Enroll a face
on each camera system so every one has its own templates:

```bash
gaze add-face front
gaze add-face rear --camera 1   # 1 is the first [[cameras.fallback]] entry
```

`gaze refine-face` takes `--camera` too, and the GUI's Add Face dialog shows a
Camera choice when fallback systems are configured. Faces from all camera
systems are matched together, so either camera can unlock.

Fallback systems can only be set in `/etc/gaze/config.toml`. `gaze config set`
cannot change them, and saving settings from the GUI keeps them. Restart `gazed`
after editing them. `gaze doctor` checks every camera system.

### Dark-frame rejection

Gaze rejects frames that are too dark before running face detection:

```toml
[cameras]
dark_luma_threshold = 20
```

With the default, a frame is skipped when its mean luminance (0-255, BT.601 weighted) falls below 20. Raise it to reject dimmer scenes, lower it to be more permissive.

### Tablet mode on 2-in-1s

On a 2-in-1 the camera sits in the screen bezel and turns with it, so in portrait
or upside-down tablet mode the frames arrive sideways and the face detector finds
nothing. Gaze reads the same orientation sensor your desktop uses for auto-rotate
(through `iio-sensor-proxy`) and turns RGB and IR frames upright before detection.
The enrollment preview turns with them.

```toml
[cameras]
auto_rotate = true
```

- Machines without an accelerometer, or without `iio-sensor-proxy` running, are
  unaffected: frames are used exactly as captured and nothing extra runs.
- When the sensor reports a clear orientation, Gaze applies that one rotation.
  It costs no extra detection work.
- When the device lies flat, the sensor has no orientation to report. Only then,
  and only after the upright frame shows no face, Gaze also tries the other three
  rotations on every fifth such frame and keeps whichever one finds a face.
- The rotation only decides which way a frame is turned. Recognition, liveness,
  and the match threshold run unchanged on the result, so it cannot make a face
  pass that would otherwise fail.
- If a laptop's sensor reports the wrong orientation in normal use (a known issue
  on some models), set `auto_rotate = false`.

This setting is only available in the config file, not in the GUI or `gaze config set`.

## Infrared (IR) camera

Gaze supports Windows Hello-style infrared (IR) cameras to enable multi-camera hybrid authentication. The `ir` setting may point directly to the IR camera's `/dev/video*` node:

```toml
[cameras]
ir = "/dev/video2"
emitter_enabled = false
```

You can also resolve the node by USB VID:PID (here it picks the mono/IR node),
or use an IR PipeWire/GStreamer source:

```toml
[cameras]
ir = "usb:046d:085e"
# ir = "pipewiresrc target-object=<pipewire-target>"
```

When you configure an IR camera alongside RGB, Gaze captures templates from both
during enrollment, then combines their results during verification according to
the configured `hybrid_policy`.

If the configured IR camera is not connected, for example a USB IR camera on an
undocked laptop, Gaze enrolls with the RGB camera alone unless the policy is
`and`. Verification only continues with RGB alone under `or`. Every other policy
fails face authentication and falls back to your password, so unplugging the IR
camera is never weaker than covering its lens.

### IR only

To authenticate with the IR camera alone and never open the RGB camera, set
`rgb` to an empty string. Commenting the key out is not enough, because a
missing `rgb` means `"primary"`.

```toml
[cameras]
rgb = ""
ir = "/dev/video2"
```

In the GUI, pick **None (IR only)** as the RGB camera source. `gaze config`
offers the same choice. Your profile needs IR templates, so enroll (or add
captures) after switching. `hybrid_policy` has no effect with one camera.

### IR frame size override

Some laptop IR cameras advertise several resolutions but only stream valid frames
at their native one. Gaze picks the largest mode it can negotiate, so on those
cameras the IR feed comes out solid green or corrupted. Force the native size
instead:

```toml
[cameras]
ir = "/dev/video2"
ir_frame_width = 340
ir_frame_height = 340
```

- Set both keys or neither. Each must be between 1 and 4096. Leave them out to
  let Gaze negotiate the size, which is the default.
- If the camera cannot open at the forced size, Gaze logs a warning and falls back
  to negotiating the size, so a wrong value never leaves face authentication without a camera.
- The override applies only to the IR camera. On Dell and Realtek modules that
  Gaze forces into 640x480 YUY2 mode, it replaces that 640x480.
- In the GUI, turn on **IR Frame Size Override** under Hardware. From a terminal, run
  `gaze config set cameras.ir_frame_size 340x340`, or use `auto` to go back to negotiating.
- The daemon must be at least as new as the GUI or CLI that sets the override.
  An older daemon rejects it and leaves the rest of the configuration unchanged.

### Virtual IR nodes (userspace bridges)

Authentication only opens camera nodes backed by physical hardware: a PCI or USB
device in sysfs, or a platform device that the device tree or ACPI describes,
such as the Apple Silicon ISP. A userspace bridge that relays a sensor into a virtual node —
for example a v4l2loopback device for an IPU6 IR sensor — cannot prove that on
its own, so the daemon refuses it for privileged capture. Declare the bridge's
provenance instead:

```toml
[cameras]
ir = "/dev/video42"
ir_source_marker = "/run/surface_ir_bridge_dev"
# ir_source_driver = "ipu3-cio2"   # optional: pin the source's bound driver
```

- `ir_source_marker` is a file the privileged bridge writes. Its first line is
  the `/dev/video*` path of the physical node it relays. It must be a regular
  file owned by root that only root can write, and every directory above it must
  be owned by root and not writable by other users. Only a privileged bridge can
  create it, which is what makes it a trust anchor. These keys can only be set
  in the config file.
- An optional second line names the virtual node the bridge feeds. When it is
  present, it must be the same device as `cameras.ir`, which stops a stale or
  unrelated marker from vouching for a different node.
- The named source must itself be a physical camera, and when
  `ir_source_driver` is set it must also be bound to that driver.
- The virtual node must not be writable by unprivileged users: anyone who can
  feed it could replay recorded footage as authentication. Gaze refuses the node
  when a user other than root, or anyone outside its group, can write to it.
  Drop the `uaccess` udev tag and keep `root:video` `0660` permissions.

This setting is only available in the config file, not in the GUI.

### Nonphysical RGB cameras (opt-in)

Privileged RGB capture also refuses virtual nodes such as v4l2loopback. If your
RGB frames reach a V4L2 node through a relay with no bridge marker, opt in:

```toml
[cameras]
allow_nonphysical_rgb = true
```

`rgb = "primary"` still prefers a physical camera and falls back to the first
virtual node only when there is none. IR capture is not affected.

The node must still refuse unprivileged writers, as with a bridged IR node.
Members of the node's group count as trusted, so `root:video` `0660` is only
safe if you trust everyone in `video`. systemd's `70-uaccess.rules` grants the seat user a
write ACL on every V4L2 node, and a later `TAG-="uaccess"` rule does not remove
it; shadow that file in `/etc/udev/rules.d/` to skip the node. To accept the
user-writable node instead:

```toml
[cameras]
allow_nonphysical_rgb = true
allow_untrusted_rgb_writers = true
```

With this set, any process running as the seat user can feed the camera
recorded footage and pass face authentication. `gaze doctor` and the daemon log
warn while it is on.

Both keys live only in `/etc/gaze/config.toml`. The GUI and `gaze config` leave
them untouched; restart with `sudo systemctl restart gazed` after editing.

### Parallel RGB + IR capture

By default (`parallel_capture = "auto"`), verification captures RGB and IR at the same time when they are separate hardware functions, and one at a time (RGB, then IR) when they share one. Capturing sequentially lets single-function webcams that cannot stream their RGB and IR sensors at once (for example the Logitech BRIO 4K, `046d:085e`) still use hybrid authentication, at the cost of latency: the two capture phases add up.

If a parallel attempt loses a camera stream anyway, gazed retries that attempt one camera at a time and keeps that camera pair serial until it restarts. If a camera also fails on its own, for example because a video call is using it, gazed goes back to parallel capture on the next attempt. To always capture serially:

```toml
[cameras]
ir = "/dev/video2"
parallel_capture = "never"
```

Before this default changed, every save by `gaze config` or the GUI wrote `parallel_capture = "never"`. Gaze therefore changes `"never"` to `"auto"` once in a config with no top-level `version` key, and writes `version = 1` so a later `"never"` stays. If you had chosen `never` on purpose, set it again after upgrading.

| Value | Behavior |
| --- | --- |
| `never` | Always capture RGB, then IR. Works on every camera. |
| `auto` (default) | Capture in parallel only when RGB and IR are separate hardware functions. |
| `always` | Always capture in parallel. Choose this only after confirming your camera supports simultaneous streaming. |

`auto` resolves each configured source to its `/dev/video*` node and compares the hardware function behind it (for USB cameras, the sysfs USB interface the node hangs off). Two nodes on the same function are substreams of one device that only streams one mode at a time, so they stay serial even though their node numbers differ. This is the BRIO case, where `/dev/video0` and `/dev/video2` share a single UVC function.

The default `rgb = "primary"` means the first color `/dev/video*` node. Rather than guess which one that is, `auto` asks the question from the IR side: does the IR camera's own function also expose a colour node? If it does, the IR camera is a dual-sensor device that `primary` may well resolve to, so capture stays serial. If the IR function is infrared-only, it cannot be whatever `primary` turns out to be, and the two stream at once. An unresolvable `rgb` value is treated the same way. If nothing can be enumerated at all, `auto` keeps the serial path.

Parallel capture only changes *when* each spectrum is captured, never whether both have to pass. `hybrid_policy` behaves identically in both modes. The speedup is also bounded by face detection, which both spectra share, so expect a real improvement rather than a halving.

Some Windows Hello webcams expose their RGB and IR sensors through one USB Video
Class function and cannot stream both at once. Enrollment still works because it
captures only short bursts, but parallel RGB+IR verification can drop the IR
stream mid-loop (`IR camera stream stopped unexpectedly`) and fall back to your
password. gazed retries such an attempt one camera at a time; if it keeps
happening, set `parallel_capture` to `never`. Enrollment always captures from one camera at a time, regardless of
this setting.

The Logitech BRIO 4K (`046d:085e`) is a known example. That's the original BRIO, not the newer Brio 300/500/100, which use different product IDs.

### IR emitter blaster

Many IR cameras automatically light their infrared LED when streaming starts. If yours does not, set `emitter_enabled = true` to manually drive the emitter during authentication.

Gaze resolves the underlying `/dev/video*` node from the PipeWire camera, matches USB cameras by VID:PID against a small built-in table, and probes for the standard Microsoft Face Authentication UVC control. The files under `crates/gaze-core/ir-profiles/` describe USB UVC extension-unit requests only.

Non-USB emitters driven over I2C use the reviewed profiles in `crates/gaze-core/ir-profiles/i2c/`, which are compiled into Gaze and never read from user configuration. The only one today is the Surface Pro 4 OV7251 sensor. It needs:

- The `i2c-dev` kernel module loaded, so the sensor's `/dev/i2c-*` bus exists. To load it at every boot, run `echo i2c-dev | sudo tee /etc/modules-load.d/i2c-dev.conf`.
- A userspace bridge that relays the IPU3/CIO2 IR stream into a v4l2loopback device at `/dev/video42` named `Surface IR Camera`, and writes the path of the CIO2 source node to `/run/surface_ir_bridge_dev`. Point `cameras.ir` at `/dev/video42` and set `cameras.ir_source_marker` to `/run/surface_ir_bridge_dev` — the same marker doubles as capture provenance for the virtual node (see [Virtual IR nodes](#virtual-ir-nodes-userspace-bridges)).
- The `ov7251` driver bound to `i2c-INT347E:00`.

Gaze uses the I2C bus on the adapter where the sensor is bound. Before writing,
it checks that a driver has claimed the sensor's address; it then changes only
the emitter bit and reads the register back. `gaze doctor` reports which check
failed. This register value has only been verified with the Surface Pro 4 wiring,
so it may not work with other Surface models or OV7251 devices.

On the IR path, liveness uses eye-motion analysis across frames; the RGB MiniFASNet model is not applied to infrared. You can add an IR anti-spoof model with `ir_model`; see [IR anti-spoof model](#ir-anti-spoof-model).

Driving the emitter blaster needs read/write access to the IR `/dev/video*` node. The daemon runs as root and is a member of the `video` group, so the default `root:video` device permissions are sufficient; no extra udev rule is required.

## Authentication options

Gaze skips face authentication in sessions where the camera is unlikely or unsafe to use:

```toml
[auth]
abort_if_ssh = true
ssh_trusted_hosts = []
abort_if_lid_closed = true
abort_before_first_resume = false
require_confirmation_lock_screen = false
require_confirmation_elevation = true
require_attention = false
prewarm_ir_on_resume = false
resume_grace_ms = 0
start_delay_ms = 0
start_delay_scope = "screen_lock"
```

`abort_if_ssh` asks logind whether the D-Bus caller's session is remote, falling back to the caller process environment and ancestry where logind is unreachable. For elevation prompts (`sudo`, `su`, `doas`, `run0`, polkit and `pkexec`) it also refuses face authentication while the user has any open remote login session. A command started over SSH can reach those prompts through a process outside the SSH session, such as a tmux server started at the desk, `systemd-run --user`, or polkit's socket-activated agent helper, and the camera would see whoever sits at the desk. Lock screens and login greeters are not affected. While you are signed in over SSH, `sudo` at the desk asks for your password.

Some remote sessions are not you: a monitoring or backup script on another machine of yours that keeps an SSH connection open (an OpenSSH `ControlPersist` master never closes while it is reused), or an editor's remote extension. Such a session switches face authentication for elevation off for as long as it stays open. `ssh_trusted_hosts` lists hosts you trust: remote sessions from them do not count for this check. Hosts are matched against logind's `RemoteHost`, usually the client's IP address: `loginctl show-session <id> -p RemoteHost` shows it, and the refusal in `journalctl -u gazed` names the host that caused it. List IP addresses rather than names: with `UseDNS yes` in `sshd_config`, `RemoteHost` holds the client's reverse DNS name, which is compared exactly (case included) and is only as trustworthy as that DNS. `"*"` trusts every host, which checks only the session the prompt runs in. Only list hosts you trust as much as the desk itself: a login from a listed host can reach an elevation prompt at the desk the same way as above. The list never lets a prompt that runs inside an SSH session through, and it is not shown in the desktop settings.

```toml
[auth]
ssh_trusted_hosts = ["192.168.1.20"]
```

`abort_if_lid_closed` reads ACPI lid state when available and is ignored on systems without a lid sensor. When logind is configured to suspend on lid close, a closed lid holds the attempt for up to 3 seconds instead of refusing it outright: if the suspend starts, face authentication resumes after wake rather than failing in the locker that came up on lid close. See [Suspend during an attempt](/guide/how-it-works#suspend-during-an-attempt).

Aborting face authentication when you type a password is not a key in this file. It is a property of the PAM stack: [simultaneous mode](/guide/pam#what-gaze-installs) (`pam_gaze.so simultaneous`) stands Gaze down as soon as you submit a password, and [retry mode](/guide/pam#retry-after-a-rejected-password) (`pam_gaze.so retry`) gives face authentication one more attempt if that password turns out to be wrong.

`abort_before_first_resume` refuses face authentication until the machine has suspended and woken at least once, so the first authentication of a boot always falls through to the password. On GNOME that password is what unlocks the login keyring; authenticating with your face instead leaves the keyring locked and GNOME asks for the password again a moment later. With this enabled you type the password once at the GDM login and then unlock with your face for the rest of the session.

Gaze arms the gate from logind's `PrepareForSleep` signal, the same signal `resume_grace_ms` uses, so hibernation counts as well as suspend. The state lives in `gazed` and is not persisted: if the daemon restarts, the next authentication is blocked again until the next resume. It applies to every surface, including `gaze test` and the GUI's test button, so a test right after boot will report a failure until you suspend once.

`require_attention` holds a face match until you face the camera with both eyes open for several frames in a row, so face authentication does not pass while you are looking away or asleep. It checks head pose and the duress eye-state model, not where your pupils point. The eye model loads even with `[duress]` off; if it cannot load, face authentication fails closed and falls through to the password. The setting is only read from `config.toml`: `gaze config set` refuses it, and saving from the GUI keeps it.

`require_confirmation_lock_screen` and `require_confirmation_elevation` each add a manual intent check step after a successful face match, and can be toggled independently. `require_confirmation_lock_screen` covers the lock screen and login/greeter screens (e.g. GDM); `require_confirmation_elevation` covers elevated auth prompts (`sudo`, `su`, `doas`, `run0`, polkit, `pkexec`). Both PAM modules honor them.

`require_confirmation_elevation` is on by default. Without it, any program running as you can start `sudo` on a pseudo-terminal it opened itself, or trigger a polkit prompt, and get root the moment your face is in view, with the camera light as the only sign. Your password would otherwise have stopped it. Turn it off only if you accept that trade. `require_confirmation_lock_screen` stays off by default, because unlocking your own session grants nothing a program already running in it lacks.

When confirmation is disabled, a successful match replaces the camera prompt with "Face Verified." and authentication continues immediately without waiting for input.

With the standard sequential `pam_gaze` mode (e.g. `sudo`, `gdm-face`):
- In a text-based (TTY) environment such as `sudo` in a terminal, it asks for text confirmation after the face match ("Press Enter to confirm, Esc to cancel").
- On the GNOME lock screen, GDM login screen, and unified Cinnamon lock screen (with the Gaze Extension active), it shows "Face Verified. Press Enter to confirm." below the password field (or presents a dedicated "Confirm Face Unlock" button); press Enter or click the button to confirm. If the extension is inactive, the login is denied, because the extension is the expected confirmation channel on GNOME and Gaze will not silently skip the confirmation you asked for.
- Where there is no controlling terminal but the PAM conversation can still prompt (e.g. `hyprlock`), it asks "Face Verified. Type 'yes' to confirm." An empty answer never counts as consent there: hosts that answer unknown prompts with `""` would otherwise auto-confirm without the user doing anything.
- KDE's biometric slots (`kde-fingerprint`, `kde-smartcard`, `kde-face`, `plasmalogin-fingerprint`) and the SDDM/Plasma Login Manager login forms cannot answer a confirmation prompt. When `require_confirmation_lock_screen` is enabled, Gaze returns `PAM_IGNORE` (`PAM_AUTHINFO_UNAVAIL` in `kde-face`) before scanning and leaves password authentication available instead of bypassing confirmation. `gaze doctor` warns about this fallback. Use a surface that can show a confirmation dialog, or explicitly disable the toggle if unconfirmed face unlock is intended.
- GDM runs GNOME with the Gaze Extension, so confirmation is enforced there or the login is denied.

A "text-based (TTY) environment" means Gaze can open the process's controlling terminal (`/dev/tty`), which is how `sudo` itself finds the terminal to prompt on. Redirected standard input does not change that, so `echo 1 | sudo tee /tmp/1` still confirms from the keyboard. When there is no controlling terminal at all (a management console such as Cockpit that drives PAM over a framed stdio protocol, or a service started without one), nobody can press a key, so Gaze neither prints a terminal banner nor waits for one; the face match is refused and the stack falls through to the password.

Callers that set the PAM `PAM_SILENT` flag, `sudo` among them, receive no messages through their own conversation. For the terminal services (`sudo`, `su`, `doas`, `login`) Gaze still writes the camera prompt and the verdict to the controlling terminal, so a terminal user keeps the "Please look at the camera" / "Face Verified." feedback. Other callers, including a lock screen that happens to have inherited a terminal, never get terminal output or a terminal confirmation; they confirm through their own dialog instead.

With simultaneous mode (`pam_gaze.so simultaneous`):
- In terminal services (`sudo`, `su`, `doas`, `login`) and polkit dialogs, the password prompt comes up immediately so you are never blocked. Lock screens and greeters answer prompts in a way Gaze cannot withdraw, so there the scan runs first and the password is asked for afterwards, exactly as in sequential mode.
- If face verification succeeds before you finish entering your password:
  - In a text-based (TTY) environment, it cancels the password prompt and asks for text confirmation ("Press Enter to confirm, Esc to cancel").
  - In a graphical Polkit environment:
    - On **GNOME and Cinnamon** (with the Gaze Extension active), it hides the password field, focuses the "Authenticate" button, and lets you confirm by pressing Enter or clicking the button. If the extension is inactive, confirmation is still required. The desktop dialog normally does not accept an empty password, so type your password instead; Gaze passes it to the rest of the PAM stack.
    - On **KDE Plasma & LXQt**, it prompts you to press "OK" to confirm.
    - On **Hyprland**, it prompts you to press "Authenticate" to confirm.
    - On other graphical environments, it prompts you to press "Enter" to confirm.

`resume_grace_ms` delays face verification on system resume by the specified number of milliseconds (e.g. `3000` ms) to allow slower displays/GPUs to initialize and repaint, preventing verification from occurring behind a blank screen. Set to `0` to disable the delay. The most it accepts is `10000`; `gaze config set` refuses more, and a larger value in the file is treated as `10000`, which the next saved change writes back to the file.

`prewarm_ir_on_resume` opens a direct V4L2 IR camera (one that streams `GREY` or `NV12`) the moment the machine wakes with a locked session, before any prompt asks for face authentication, and keeps it open for up to 4 seconds. A lock screen that starts scanning right after wake, such as GNOME's, then skips the camera's cold start and unlocks a little faster. The camera light comes on at every wake, including on lock screens like KDE's that do not scan until you raise the password prompt, so it is off by default. It is ignored while `resume_grace_ms` is above `0`, since that setting asks Gaze to leave the camera alone right after a resume. The setting is only read from `config.toml`: `gaze config set` refuses it, and saving from the GUI keeps it.

`start_delay_ms` delays face verification by the specified number of milliseconds, not only after suspend. Set to `0` to disable the delay. Like `resume_grace_ms`, it is capped at `10000`, since a sequential PAM prompt waits through the whole delay before it asks for the password.

A start delay can help if your lock screen unlocks as soon as you lock it. Lockers
start authentication at different times: hyprlock starts its PAM stack when it
launches, and KDE starts scanning as soon as its lock screen appears. If you are
still in front of the camera, Gaze may recognize you and unlock immediately. A
delay of `3000`-`5000` ms gives you time to step away. GNOME does not need this
delay because face authentication begins only after you dismiss the lock shield.

The delay is measured from when the session locked, not from each attempt, so a
second try during the same lock does not wait all over again. Gaze learns the lock
time from logind's `LockedHint`, which GNOME, KScreenLocker and hyprlock all set.
Where nothing sets it, every attempt waits the full delay.

`start_delay_scope` controls which prompts wait:

| Value | Effect |
| --- | --- |
| `all` | Every face authentication prompt waits, `sudo` and polkit prompts included. |
| `screen_lock` (default) | Only screen lockers wait. `sudo`, `su`, `doas`, `run0`, polkit, `pkexec` and display-manager greeters start scanning immediately. |

Neither scope delays `gaze test` or the GUI's test button. Those call the daemon directly, with no PAM prompt and no locker to step away from, so they always start scanning at once. The `resume_grace_ms` wait still applies to them, because that one is about the camera and display settling after suspend.

The default `screen_lock` scope gives you the delay on your lock screen without a slow `sudo`:

```toml
[auth]
start_delay_ms = 3000
start_delay_scope = "screen_lock"
```

Gaze tells these apart by the PAM service name of the prompt, which is the only signal that works everywhere. On GNOME, for example, the same process drives both the lock screen and polkit dialogs, so nothing about the caller itself distinguishes them. A service Gaze does not recognize counts as a screen lock, so an unusual locker keeps the delay you configured rather than silently losing it. `gdm-face` counts as a screen lock by name, because GDM uses it for both the greeter and the lock screen; when the active session is a greeter the daemon reclassifies it as a login so the greeter does not wait.

To see what your prompts report, watch the daemon while you trigger one:

```bash
journalctl -u gazed -f | grep 'Face auth requested'
```

Four things to keep in mind:

- The scope is only honored by a daemon new enough to know about it. Package upgrades restart `gazed` if it was already running, but if you built or installed Gaze some other way and the old daemon is still live, the delay keeps applying to every prompt. Run `sudo systemctl restart gazed` if `screen_lock` appears to be ignored.
- On resume from suspend, Gaze waits for whichever of `start_delay_ms` and `resume_grace_ms` is longer. The two do not stack.
- `resume_grace_ms` ignores `start_delay_scope`. It exists so the display can repaint after suspend, which has nothing to do with which prompt is asking, so it still applies to the first authentication after a resume whatever that prompt is.
- With a sequential PAM stack (`hyprlock-gaze`, the default), `pam_gaze.so` runs before the password module, so the delay also postpones the point at which a typed password is accepted. You can type during the delay, but your first Enter may be consumed while PAM is still inside Gaze, requiring a second press. This is the same behavior as the existing wait while a face scan is in progress. The simultaneous stack (`hyprlock-gaze-simultaneous`) does not avoid it: on a lock screen simultaneous mode also scans before it asks for the password.

After updating the configuration, restart the daemon to apply the changes:

```bash
sudo systemctl restart gazed
```

## Storage paths

Gaze manages these storage locations for you, so you do not need to configure them:

- User embeddings: `/var/lib/gaze/users`
- Account owners of those embeddings: `/var/lib/gaze/.gaze-owners`
- Duress lockouts: `/var/lib/gaze/duress`
- Downloaded models: `/var/cache/gaze`

Models are auto-downloaded on first run if missing.

Enrolled faces and duress lockouts are stored by username, and Gaze records which account owns
them. When a local account is removed from `/etc/passwd`, Gaze deletes both right away, so an
account created later with the same name does not inherit them, even with the same UID or the same
home directory. If `gazed` was not running, it catches up when it starts or when the account next
uses Gaze. Renaming an account or changing its UID has the same effect: enroll again afterwards.
Changing the password or moving the home directory does not.

A new account with the same name and the same UID can still inherit the old faces when Gaze has no
way to see the deletion:

- The account was deleted and recreated while `gazed` was not running, and `/etc/passwd` was
  changed again before it started. Gaze looks at the current file and at the backup
  `/etc/passwd-`, which holds only the version before the last change.
- The account was already recreated before you upgraded to a version of Gaze with this check.
- The account is not in `/etc/passwd`, for example with LDAP, SSSD or systemd-homed. Gaze then
  compares only the UID, because such accounts can also be missing while the network is down.

In these cases run `sudo gaze clear-user --user <name>` before you delete the account, or before
the new owner starts using it.

## Encrypt face templates with the TPM

Template encryption defaults to **on** for new installations and configurations
that omit this setting. It requires a usable TPM 2.0 chip. Existing configurations
that explicitly set `encrypt_templates = false` remain opted out; their embeddings
are plaintext under `/var/lib/gaze/users`, readable only by root. To enable encryption:

```toml
[storage]
encrypt_templates = true
```

When enabled, `gazed` seals a random AES-256 key to the TPM and stores every
embedding AES-256-GCM encrypted under it. The sealed key lives in
`/var/lib/gaze/tpm/dek.blob` and can only be unsealed by **this** TPM, so a stolen
disk (or a backup restored on another machine) cannot be decrypted without access
to that TPM. The `GZE2` format also authenticates the account name and embedding
filename, including its RGB/IR suffix: moving ciphertext to another account or
changing its spectrum makes authentication fail. Face labels can still be renamed
without re-encryption. This does not protect against privileged code on the running
machine, account-name reuse, or replay of an older valid template for the same account.

Behavior to be aware of:

- **Fail-closed.** If `encrypt_templates = true` but no usable TPM is found, the
  daemon refuses to start rather than silently writing unprotected biometrics.
  Check `journalctl -u gazed` and either fix the TPM (e.g. enable it in firmware)
  or explicitly set the flag to `false` to accept plaintext storage. Disabling
  template encryption also disables keyring/wallet unlock, which requires encryption.
- **Machine binding only.** The key is sealed to the TPM's storage hierarchy
  with no PCR policy, so firmware, kernel, and Secure Boot updates do **not**
  lock you out. It protects against the disk leaving the machine, not against
  boot-chain tampering on the machine itself. Daemon startup, credential enrollment,
  and `gaze doctor` warn if state storage appears unencrypted or its encryption
  cannot be verified. Detection is best effort: visible dm-crypt backing paths are
  recognized; inaccessible sysfs, network, overlay, or unsupported storage layouts
  produce an unknown-status warning. Full-disk encryption must cover the state
  storage, not just your home directory. Root can still recover secrets after unlock.
- **Automatic migration.** When encryption is on, `gazed` encrypts existing
  plaintext templates and rebinds older `GZE1` ciphertext on startup, as long as
  the store has never been committed as encrypted by this version. This covers
  upgrades and enabling encryption by editing the file. Once the store is recorded
  as encrypted, startup rejects any plaintext or legacy ciphertext added later.
  Enabling encryption through `gaze config` or the GUI migrates immediately.
  Turning encryption off decrypts current-format templates,
  which also needs the TPM that sealed them. Migration stages a complete replacement
  store and atomically exchanges directories, so it needs enough free space for a
  second copy and a filesystem supporting atomic directory exchange. Unsupported
  filesystems fail without publishing a partial conversion. A failed live config
  save restores the old store.
- **Upgrades without a TPM.** A store enrolled before encryption became the
  default, on a machine with no TPM, keeps working: `gazed` sets
  `encrypt_templates = false` and logs a warning instead of refusing to start.
  New installations without a TPM still fail closed.
- **TPM reset.** If the TPM is cleared, the sealed key (and therefore the
  encrypted templates) becomes unrecoverable. Archive or remove the unreadable
  template store and stale `/var/lib/gaze/tpm`, then re-enroll. The daemon will not
  start with a sealed key it can no longer unseal.

Apply changes with:

```bash
sudo systemctl restart gazed
```

### Repair a store rejected at startup

Upgrades migrate automatically. If startup reports `unbound or plaintext templates
require explicit migration`, plaintext or `GZE1` templates appeared in a store that
was already encrypted, for example from a restored backup. Only migrate a store whose
account-directory ownership you trust; if in doubt, re-enroll instead.

```bash
sudo systemctl stop gazed
sudo gazed --migrate-legacy-templates
sudo systemctl start gazed
```

The maintenance command does not load camera/inference models. A process lock
prevents it from running concurrently with the daemon. Failed staging leaves the
original store intact.

The old `dek.pub` / `dek.priv` key pair is upgraded automatically to a single
owner-only `dek.blob` after successful unsealing. An incomplete legacy pair is an
error, not permission to create a replacement key: restore the missing blob from
backup. A malformed bundle never falls back to the old files. If a bundle and
legacy files coexist, their sealed blobs must match; conflicting key files are
preserved and startup fails rather than choosing a key or deleting either set.

Enrollment likewise publishes a fully synced batch before evicting old templates.
Interrupted staging and deletion directories are excluded from matching and cleaned
on startup. Names beginning with `.gaze-` are reserved for internal storage;
pre-existing labels with that prefix must be renamed or removed before migration,
not silently discarded. If storage rollback itself fails, matching and mutations fail closed
until restart; both complete store copies are retained for recovery.

## Unlock GNOME Keyring after a GDM or greetd face login

`storage.unlock_gnome_keyring` defaults to `false`. It requires TPM template
encryption and liveness; if either is missing the option is ignored and the
daemon logs why. Run `gaze keyring` for each user after enabling it. Users who
skip it keep logging in with face and are prompted for the keyring as before.
Read the security notes in
[GNOME Keyring setup](/guide/gnome#optional-tpm-backed-keyring-unlock) first:
the stored password is recoverable by root on this machine.

## Unlock KWallet after a KDE face login

`storage.unlock_kwallet` also defaults to `false` and requires both TPM template
encryption and liveness. Enable it for KDE login wallet unlock, then run
`gaze keyring --kwallet` and `sudo gaze-kde-pam enable-login`. Its credential is
independent of GNOME Keyring. See [KWallet setup](/guide/kde#optional-tpm-backed-kwallet-unlock)
for supported login services, PAM setup, and re-enrollment requirements.

## Enrollment behavior

```toml
[enrollment]
max_templates = 2
min_face_size_ratio = 0.25
```

Increase `max_templates` if auth is unreliable in varied lighting. Set it to `0` to
keep every capture set without a limit.

`min_face_size_ratio` controls the smallest detected face accepted during enrollment,
as a fraction of the frame's shorter side. The default `0.25` requires the face to
occupy at least one quarter of that dimension. Lowering it permits enrollment from
farther away; for example, `0.20` permits a face roughly 25% farther away than the
default. Values from `0.10` through `0.75` are accepted.

This setting applies only during enrollment; authentication does not enforce the
same centering and proximity threshold. Choose the highest value that still feels
comfortable, since smaller face crops provide less detail for the enrolled template.

### Multi-camera and hybrid enrollment

Gaze can enroll profiles for both RGB and IR cameras. What it captures depends on your camera configuration when you enroll:

- **Single camera:** If only the RGB camera is configured (the default), Gaze captures and saves RGB templates only.
- **Dual-camera (hybrid) setup:** If both RGB and IR cameras are configured, Gaze captures from both during enrollment. Each step waits for valid, aligned frames from both sensors.

### Upgrading existing profiles

If you add or configure an IR camera after enrolling a face, your existing
profiles will contain RGB captures only.
- To see which captures each profile contains, run `gaze list-faces` or open the GUI settings. The `[RGB]` and `[IR]` badges are green when a profile has captures for that spectrum, amber when a camera is configured but the profile has no captures, and grey when no camera is configured.
- To add IR captures to an existing profile, make sure the IR camera is configured, then run:
  ```bash
  gaze refine-face <profile-name>
  ```
  You can also refine the profile in the GUI. Gaze captures the missing spectrum and adds the new templates to the existing profile.

## Liveness anti-spoofing

```toml
[liveness]
enabled = true
threshold = 0.8
max_seconds = 2.0
```

When enabled, Gaze runs a local MiniFASNet-V2 anti-spoofing model on the detected face crop after a recognition match. Authentication succeeds only when the face matches and either one frame reaches `threshold` or the best few frames show sustained near-threshold liveness.

Alongside the model, Gaze watches how far your eyes travel between frames, measured against the distance between them so it does not depend on how close you sit. A run that has accumulated several frame pairs and never seen movement above that floor is treated as a still object and refused even when the model is confident. Moving normally (breathing, blinking, small head shifts) clears it; once any pair shows movement, holding still afterwards does not undo it. On IR cameras this movement check is the whole liveness test, since the anti-spoof model is trained on colour frames.

`max_seconds` caps how long (in seconds of usable face frames) Gaze examines the camera before giving up and falling back to your password. It bounds the whole attempt, not just the liveness stage: an unrecognised face spends the same budget. Gaze calculates the frame budget dynamically using your camera's actual frame rate (e.g. 2.0 seconds corresponds to 60 frames on a 30fps webcam, or 120 frames on a 60fps camera). Frames only count while a usable face is in view, and the RGB and IR phases each get the full budget. Raise it if authentication gives up before you are ready; `gaze test` reports when a run ends this way.

### IR anti-spoof model

```toml
[liveness]
enabled = true
ir_model = false
ir_threshold = 0.5
```

`ir_model = true` adds an infrared anti-spoof model to the IR path: Alibaba DAMO's [FLIR](https://modelscope.cn/models/iic/cv_manual_face-liveness_flir/summary) classifier (about 1.3 MB, MIT). It downloads into `/var/cache/gaze` the first time it is needed and is checked against a pinned SHA-256.

With it on, an IR match needs both the eye-motion check and the model. The model scores every matched frame, and Gaze passes once at least three are scored and their average live score reaches `ir_threshold`. This is stricter than the RGB rule, so one lucky frame cannot carry an attempt. A good model score alone never unlocks.

It fails closed. If the model cannot be downloaded, loaded, or run, the IR attempt ends with an error and you enter your password. Gaze does not fall back to the motion-only check or to RGB alone.

Notes:

- These keys live only in `/etc/gaze/config.toml`. The GUI and `gaze config` leave them untouched; restart with `sudo systemctl restart gazed` after editing.
- The model's training data is private and Gaze has no measured error rates for it on laptop IR sensors. `ir_threshold` defaults to 0.5, the model's even-odds point. Test with `gaze test` before relying on it, and with `RUST_LOG=debug` to see the per-frame scores.
- Upstream notes weaker results against 3D masks and in strong light.

## Duress signal

```toml
[duress]
enabled = false
closed_threshold = 0.9
hold_ms = 600
```

Someone can hold your laptop up to your face, but they cannot make you type a password. With duress detection on, you can refuse a forced face unlock with your eyes: keep both eyes (or one) closed while the camera sees you.

How it works:

- After your face matches, Gaze runs a small local open/closed eye classifier ([Intel Open Model Zoo `open-closed-eye-0001`](https://github.com/openvinotoolkit/open_model_zoo/tree/master/models/public/open-closed-eye-0001), about 46 KB, Apache-2.0) on each eye. It downloads into `/var/cache/gaze` the first time duress is enabled. If it cannot load, face authentication fails closed and falls through to the password.
- A matched frame where either eye is closed never unlocks, and Gaze only unlocks after three matched frames in a row read both eyes open. A blink cannot let a coerced unlock through, and neither can a single frame where the classifier misreads a closed eye as open.
- If an eye stays closed for `hold_ms`, Gaze rejects the attempt and locks face authentication for that user. While locked, face unlock reports itself as unavailable and falls straight through to the password prompt without touching the camera.
- The lock is stored in `/var/lib/gaze/duress`, so a reboot or daemon restart does not clear it.
- Deleting your last face does not clear it, so enrolling a new face does not get around it either.
- It clears after a successful login with your password on a service that runs as root, has `pam_gaze.so` in its auth stack, and establishes credentials afterwards: the login greeters (`gdm-password`, SDDM, LightDM, greetd), `login`, `sudo` and `su`. A fingerprint or other password-free login does not clear it, and neither do polkit prompts, which never establish credentials. Lock screens that run as you (hyprlock, swaylock, the KDE lock screen) cannot clear it, because the daemon cannot tell that a password was used there; unlock with your password and then run `sudo -v`, or log in again. Network logins such as SSH or IMAP do not clear it, and neither does a password checked by a module other than `pam_unix`, such as `pam_sss` for a domain account. You can also clear it with `gaze duress --clear`, which requires fresh administrator authentication. `gaze clear-user` clears it as well, and asks for the same fresh authentication while the lock is set. Deleting the account also removes it.

Settings:

- `closed_threshold` is the classifier's closed-eye probability (0.5 to 0.99) needed to count an eye as shut. Lower it if a deliberate wink is missed; raise it if squinting or laughing trips it.
- `hold_ms` is how long (0 to 5000 ms) the eye must stay shut. A normal blink takes 100 to 400 ms.

The duress table lives only in `/etc/gaze/config.toml`. The GUI and `gaze config` leave it untouched. Restart with `sudo systemctl restart gazed` after editing it.

Limits to be aware of:

- Close your eye before the camera sees you. Three matched frames in a row with both eyes open unlock as usual.
- Fingerprint and other password-free logins do not clear the lock; use the password or `gaze duress --clear` as described above.
- Closing both eyes is more reliable than a wink, because Gaze only needs to see one of them shut. This matters most farther from the camera or when the image is dim, where each eye covers only a few pixels and a closed eye is more often read as open.
- The classifier works on RGB and IR frames, but it is not perfect. Test it with `gaze test` before relying on it: a held wink should end in a lockout, and `gaze duress --clear` resets it. Running `gazed` with `RUST_LOG=debug` logs the per-eye scores.

## Recommended tuning workflow

1. Start with `[security] level = "medium"`
2. Enroll one profile: `gaze add-face default`
3. Test 5 to 10 times using `gaze test`
4. If photo or screen spoofing is a concern, keep `[liveness] enabled = true`
5. If false accepts are too high, switch to `high`
6. If false rejects are too high, run `gaze refine-face default`
