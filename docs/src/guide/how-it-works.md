<!-- SPDX-FileCopyrightText: 2026 Gundu Labs -->
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# How Gaze Works

This page explains how Gaze's facial authentication pipeline works. You do not need it to use Gaze, but it can help make sense of its behavior.

## Security & liveness

Gaze provides facial authentication with local liveness anti-spoofing and support for infrared (IR) cameras.

Using an IR camera alongside RGB liveness checks helps Gaze resist presentation
attacks such as printed photos, screen replays, and videos. In high-security
environments, keep your usual system authentication, such as a password,
enabled as a fallback.

## Privacy model

- Gaze processes faces locally on your machine; it does not send face data to a cloud service.
- No cloud account is required.
- Face embeddings are stored on disk in Gaze's local data directory, which is readable only by root.
- Template encryption is enabled by default and requires a usable TPM 2.0; an existing explicit opt-out remains respected. AES-GCM binds each encrypted embedding to its account name and filename. TPM sealing protects a disk taken to another machine, not an alternate boot on the same machine: use full-disk encryption too. See [template encryption and legacy migration](/guide/configuration#encrypt-face-templates-with-the-tpm).
- If you enable [GNOME Keyring unlock](/guide/gnome#optional-tpm-backed-keyring-unlock), your account password is additionally stored in a TPM-protected record so a face login can unlock the keyring. That record is recoverable by root on this machine; read the security notes before turning it on.

## Authentication pipeline

```mermaid
flowchart LR
  camera["Camera<br>RGB or IR"] --> detect["Detection<br>SCRFD"] --> align[Alignment] --> embed["Embedding<br>ArcFace"] --> match[Match] --> live["Liveness<br>MiniFASNet-V2"]
```

At a high level, authentication works as follows:

1. Gaze captures a frame from your configured GStreamer camera source.
2. The SCRFD detector locates a face and its landmarks.
3. Gaze aligns the face to a standard input shape.
4. The ArcFace recognition model converts the face into an embedding vector. It uses MobileFaceNet by default and ResNet50 at the `high` and `maximum` security levels.
5. Gaze compares the embedding with your enrolled profiles. If both RGB and IR cameras are active, it combines their results according to the configured hybrid policy. Depending on that policy, either or both cameras must match, or Gaze can fall back to IR when the scene is dark.
6. If liveness checks are enabled, MiniFASNet-V2 checks the face crop for spoofing. On the IR camera path, Gaze instead checks for eye movement across frames, plus the FLIR IR anti-spoof model when `liveness.ir_model` is on.

Authentication succeeds when the configured similarity, hybrid-camera, and enabled liveness rules pass.

## One authentication attempt

Everything below happens once per `gaze test`, PAM prompt, or lock screen unlock. The
same daemon code runs on every surface, so a problem you can reproduce with
`gaze test` is the same problem the lock screen hits.

### Before the camera opens

1. The client claims the daemon over DBus. A claim binds the run to one user,
   and the client releases it when it finishes. A claim that is never released is
    reclaimed after 5 minutes so an abandoned claim cannot keep the camera busy.
2. Gaze checks three refusals in order: no suspend or resume since boot
   (`auth.abort_before_first_resume`), the caller sits inside an SSH session or, for an
   elevation prompt, you have any remote session open (`auth.abort_if_ssh`), and the laptop lid is closed (`auth.abort_if_lid_closed`). Any of
   them ends the attempt before a camera is touched. A closed lid is the exception when
   logind is set to suspend on lid close: see [Suspend during an attempt](#suspend-during-an-attempt).
3. Gaze works out which spectra can run. RGB runs when `cameras.rgb` is set *and* you have
   RGB templates enrolled; IR runs on the same rule. If neither can run, or if
   `security.hybrid_policy = "and"` demands both but you enrolled only one, the attempt ends
    here rather than proceeding with incomplete evidence.
4. `auth.start_delay_ms` and `auth.resume_grace_ms` hold the capture back. Time the screen has
   already been locked counts against the delay, so a screen locked longer than
   `start_delay_ms` starts immediately. The lid is checked once more after the delay, since it
   can close while Gaze waits.

### Suspend during an attempt

A locker started on lid close, such as hyprlock from hypridle's `before_sleep_cmd`, asks
for face authentication a moment before the machine sleeps. Without special handling that attempt
fails against a closed lid or a black frame, and the locker shows a password prompt after
resume with Gaze no longer scanning.

Gaze follows logind's `PrepareForSleep` signal so such an attempt is held instead:

- If the system is already suspending when the request arrives, the request waits for the
  resume.
- If the lid is closed and logind's lid action (`HandleLidSwitch`, or its `ExternalPower`
  and `Docked` variants) is a suspend or hibernate, Gaze waits up to 3 s for the suspend to
  start before refusing. A docked laptop, or one set to `ignore` or `lock`, is refused at
  once as before.
- If the suspend starts during the start delay or mid-capture, the cameras are released and
  the attempt pauses.

After the resume the attempt starts over with `auth.resume_grace_ms` as its delay. If the
lid is still closed then, `auth.abort_if_lid_closed` refuses it. A client that cancels
while the attempt is held ends it as usual.

### Opening the camera

5. The configured source resolves to a kernel `/dev/videoN` node, which is captured
   directly with `v4l2src`. `primary` means the first color node, a PipeWire target
   resolves to the node behind that same camera, and a `/dev/videoN` path or USB
   `vid:pid` names its node outright. The user-session PipeWire socket is never
   connected to: it is controlled by the user being authenticated. A source with
   no kernel node, including a hand-written GStreamer pipeline, is refused. The one
   exception is `primary` on cameras that only libcamera can drive, such as Intel
   IPU MIPI cameras: when the chosen node can only be driven through libcamera, or
   no color node is visible, the daemon runs `libcamerasrc` itself.
6. The pipeline gets 500 ms to reach the playing state. A slower camera is not treated as a
   failure: the frame loop reports any error that arrives later.
7. Unprivileged previews (for example the GUI camera view) may still open a
   `pipewiresrc` pipeline in the user's own session, where trusting that session
   is correct. Authentication and enrollment never do.

### Reading frames

8. **Warm-up.** Sensors that run their own auto-exposure stream black frames for a moment after
   the pipeline starts, so an early dark frame says nothing about the room. For up to 2 seconds
   those frames are ignored instead of reported. The grace is conditional: if the stream has not
   brightened at all after 1 second and at least 8 frames, Gaze concludes nothing is warming up
   and reports the darkness immediately. The grace is also spent the moment the stream is ever
   lit, so a lens covered mid-scan is reported at once. The warm-up is skipped entirely when a
   dark RGB frame would hand the camera straight to IR, so hybrid setups keep their immediate
   hand-off.
9. **Dark gate.** A frame whose mean luma is below `cameras.dark_luma_threshold` (default 20)
   is `TooDark` and never reaches the detector.
10. **Detection and matching.** The detector finds a face and landmarks, the face is aligned,
    the recognition model produces an embedding, and the embedding is compared against your
    enrolled templates. An embedding is only computed for a `Usable` frame, so a frame that is
    dark or badly framed costs a detection and nothing more.
11. **RGB liveness.** When liveness is enabled, the anti-spoof model scores matching face
    crops. It passes when one score meets `liveness.threshold`, or the five strongest
    finite scores average at least 85% of that threshold. Eye-motion analysis also
    rejects a sequence confirmed static by at least two usable frame pairs. A face
    that matches but fails liveness reports
    `Face matched, but the liveness check did not pass`. The IR path requires positive
    eye-motion evidence and, when enabled, its separate IR anti-spoof model.
12. **IR.** When RGB and IR share a hardware function (or `cameras.parallel_capture = "never"`),
    the IR phase waits for RGB to release the camera, then engages the emitter if one is
    configured. Otherwise IR starts alongside RGB. If a parallel attempt loses a camera stream,
    gazed retries it one camera at a time and keeps that pair serial until it restarts, unless
    a camera also fails on its own because it is busy or broken. Windows Hello emitters
    strobe, so the IR path tolerates a run of dark frames and only reports darkness after 8
    consecutive ones. Once the stream alternates between black gaps and lit frames, a lit frame
    reaches the detector even below `cameras.dark_luma_threshold`, as long as its mean luma is
    at least 5: in a dark room the face can be well lit while the frame as a whole is not.

### Deciding

The result is a verdict plus the last capture status from each spectrum. When both spectra
ran, `security.hybrid_policy` decides how they combine. The verdict travels back to the client
over DBus, and PAM turns it into a message and a return code.

## Timeouts and budgets

A watchdog checks the deadlines every 250 ms, so a camera that stops delivering frames
entirely is still bounded.

| Deadline | Value | Measured from | What happens |
| --- | --- | --- | --- |
| Start delay | `auth.start_delay_ms`, at least `auth.resume_grace_ms` after a resume (both default 0) | the request | Capture is held back. Cancellable. |
| Pipeline start | 500 ms | `Playing` requested | Gaze stops waiting for the state change, but keeps the pipeline. |
| Camera warm-up | up to 2 s, cut short after 0.5 s and 8 frames if the stream never brightens | the first frame | Dark frames are ignored rather than reported. |
| Dark stream | 1 s | the first `TooDark` after warm-up | Attempt ends. "Need more light". |
| No face | 5 s | the last frame with a face in it | Attempt ends. "Face not detected". |
| No usable frame | 8 s | the last frame that produced an embedding | Attempt ends. Bounds a face that stays badly framed. |
| Serial RGB budget | 4 s | the RGB phase start | RGB hands the camera to IR even without a match, or without any frames at all. Only when IR also runs and capture is serial. Under `or`, RGB hands over right after warm-up if it has only seen dark frames. |
| Frame budget | `liveness.max_seconds` x camera fps, minimum 6 frames (default 2.0 s, so 60 frames at 30 fps) | frames counted only while a usable face is in view, per spectrum | Attempt ends. Logged as `frame budget spent`. Under `or` with serial capture, a spent RGB budget hands the camera to IR instead. |
| PAM setup | 5 s | connecting to the daemon | PAM stops waiting for a daemon that is running but not answering, and moves on to your password without scanning. |
| PAM backstop | 12 s plus the start delay and any `liveness.max_seconds` above 2 | the PAM prompt | PAM stops waiting. "Face authentication timed out". |
| Client backstop | 20 s plus any `liveness.max_seconds` above 2 | the DBus call | The CLI or GUI stops waiting on the daemon. |
| PAM release | 2 s | the end of the scan | PAM stops waiting for the daemon to confirm it gave the camera back. |
| Claim | 5 min | the claim | An unreleased claim is reclaimed. |

The deadlines nest deliberately: every daemon deadline fires before the PAM backstop, and the
PAM backstop fires before the client one, so you always get the specific reason rather than a
generic timeout.

## What the camera reports while it runs

Each frame produces one status. The GUI and the CLI show its text, and the daemon emits it over
DBus as `FaceStatus`.

| Status | Shown as | Means |
| --- | --- | --- |
| `Unused` | Camera is not in use... | That spectrum did not run. |
| `NoFace` | Please look at the camera... | The detector found nothing. |
| `TooDark` | Need more light... | The frame, or the face region in it, is below `cameras.dark_luma_threshold`. |
| `Clipped` | Face is clipped. Please move back... | The face touches the edge of the frame. |
| `Ready` | Hold still... | A face was found and this frame is dark, but the rolling average over the last 5 frames is not. A transient dip, not a verdict. |
| `Usable` | Hold still... | A face was found and is bright enough to match. Only these frames produce an embedding. |

`NotCentered`, `TooFar`, and `TooClose` exist too, but only enrollment checks centering and
proximity. During authentication you will never see them.

`Ready` and `Clipped` count as "a face is in view", so they hold off the no-face deadline but
not the no-usable one. That is why a face that is present but never quite usable ends at 8
seconds rather than running forever.

## How an attempt ends

| Ending | CLI | PAM message | PAM code |
| --- | --- | --- | --- |
| Match | `Face verification passed: <face>` | Face Verified. | success |
| A face was judged and did not match | `Face verification failed` | Face not recognized. Enter your password. | `PAM_AUTH_ERR` |
| Matched, but liveness did not pass | `Face verification failed` plus the liveness note | Face not recognized. Enter your password. | `PAM_AUTH_ERR` |
| Ended too dark | `Face verification failed` | Too dark for face authentication. Enter your password. | `PAM_AUTHINFO_UNAVAIL` |
| Ended with no face | `Face verification failed` | Face not detected. Enter your password. | `PAM_AUTHINFO_UNAVAIL` |
| The camera never ran, or the daemon could not be reached | `Face verification failed` | Face authentication unavailable. Enter your password. | `PAM_AUTHINFO_UNAVAIL` |
| PAM budget spent | n/a, PAM only | Face authentication timed out. Enter your password. | `PAM_AUTHINFO_UNAVAIL` |

Only a face that was actually judged returns `PAM_AUTH_ERR`. Every other ending returns
`PAM_AUTHINFO_UNAVAIL`, which tells PAM that Gaze reached no decision rather than that you
failed an attempt, so a dark room or a camera in use by another program does not count against
you. A run that ends on a hardware error is reported the same way.

The KDE lock screen's biometric slots (`kde-fingerprint`, `kde-smartcard`, `kde-face`) are the exception.
KScreenLocker stops calling a slot for the rest of the lock once it answers
`PAM_AUTHINFO_UNAVAIL`, so there a dark room, no face or a spent budget returns `PAM_AUTH_ERR`
and the slot stays armed. A daemon that cannot be reached or refuses the camera still returns
`PAM_AUTHINFO_UNAVAIL`. Gaze wires the first two slots so a failure never reaches
`pam_faillock authfail`, so nothing is counted.

## Reading it in the logs

`journalctl -u gazed -b` records the shape of every attempt. The lines that map to the
deadlines above:

| Log line | Meaning |
| --- | --- |
| `VerifyStart: sensing faces for user ...` | Capture is starting. Names the spectra, the liveness settings, and whether capture is serial. |
| `Attempting to open GStreamer camera: ...` | The exact pipeline. Useful for confirming which source was actually used. |
| `Opening the PipeWire camera failed ...; trying a direct V4L2 device` | A PipeWire source (unprivileged preview path) did not open, and the V4L2 retry is next. Privileged authentication captures V4L2 directly and never logs this. |
| `RGB stream never brightened: mean_luma=0` | The stream is flat dark. A closed privacy shutter, a lens cap, or a genuinely dark room. |
| `RGB face region: mean_luma=..., threshold=..., status=...` | The luma reading behind a status. The first frame of each distinct status is logged. |
| `VerifyStart: giving up after 1000ms of dark frames` | The dark deadline. |
| `VerifyStart: giving up after 5s without a detected face` | The no-face deadline. |
| `VerifyStart: giving up after 8s without a usable frame` | The no-usable deadline. |
| `VerifyStart: frame budget spent` | The frame budget. `matched=true` on the same line means the face matched but liveness did not pass. |

The PAM setup deadline is logged by the program that asked for authentication, not by `gazed`,
as `pam_gaze: gazed did not answer within 5s, skipping face authentication`. Find it with
`journalctl -b | grep pam_gaze`.

## Why multiple captures help

Each enrollment stores multiple samples across slightly different angles. IR samples
wait for the camera's exposure to settle first, since many IR cameras overshoot when
their stream starts: the brightness of lit frames has to hold within 10% for 400 ms,
or 2 seconds have to pass since the first lit frame.

That makes authentication more robust for:

- Small head rotation
- Minor lighting changes
- Appearance shifts (for example, glasses)

## Where data is stored

By default, Gaze stores its data in these locations:

- User embeddings: `/var/lib/gaze/users`
- TPM-sealed encryption key (when template encryption is enabled): `/var/lib/gaze/tpm/dek.blob`
- TPM-protected GNOME Keyring credentials (only when `gaze keyring` has been run): `/var/lib/gaze/keyring`
- Model files: `/var/cache/gaze`
- Config file: `/etc/gaze/config.toml`

## Components

- `gazed`: daemon that performs detection and recognition (crate: `gaze`)
- `gaze`: CLI client (crate: `gaze-cli`, kept separate so the client binary does not link ONNX Runtime)
- `gaze-gui`: GTK app
- `pam_gaze.so`: PAM module. It holds no camera or inference code of its own; it asks `gazed` over DBus and reports the answer back to PAM. It links `gaze-security` so it can unseal a stored GNOME Keyring credential after a successful login
- PAM integration, the GNOME and Cinnamon extensions, and KDE's biometric PAM slot for login/lock screen flow

The CLI and GUI communicate with the daemon over DBus (`com.gundulabs.Gaze`).
