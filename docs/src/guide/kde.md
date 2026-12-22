<!-- SPDX-FileCopyrightText: 2026 Gundu Labs -->
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# KDE Plasma

On the KDE Plasma **lock screen**, the `gaze-kde` package starts face unlock
automatically, without a key press. The **login greeter** is a separate program
and works differently; face authentication there is off by default. See
[Login greeter](#login-greeter) for details.

The one-line installer installs `gaze-kde` when it detects a KDE Plasma session,
so these steps are only needed after a manual install.

## Install

::: code-group

```bash [Debian/Ubuntu]
sudo apt-get install gaze-kde
```

```bash [Fedora and compatible]
sudo dnf install gaze-kde
```

```bash [openSUSE Tumbleweed]
sudo zypper install gaze-kde
```

```bash [Arch]
yay -S gaze-kde-bin
```

:::

`gaze-kde` wires up the lock screen and adds a System Settings entry. The one-line
installer installs it when it detects a KDE Plasma session.

Lock your screen and look at the camera. Face authentication runs while the password field
waits; whichever succeeds first wins. `gaze doctor` reports whether it is wired
up under "KDE lock screen".

## System Settings

On Plasma 6, `gaze-kde` adds a **Gaze** page under System Administration, built
with Kirigami. It lists enrolled faces, adds, renames and deletes them with a live
preview, tests authentication, and shows every Gaze setting. Settings stay locked
until you press **Unlock** and authorize with your administrator password. The
**Gaze Settings** launcher in the application menu opens the same page in its own
window.

**Lock Screen and Login** on its settings page turns face authentication on and off for
the lock screen and the [login greeter](#login-greeter), the same as
[`gaze-kde-pam`](#managing-it-by-hand). A switch is greyed out if you added the
`pam_gaze` line to that PAM service yourself. On Fedora, Debian, and openSUSE, Gaze also
runs in the shared authentication stack, so with a switch off a face can still be checked
after you submit the password field.

The page manages the faces of the user running it. Only one app can use the
camera at a time, so adding or testing a face fails while `gaze-gui` or another
client is enrolling, and a login or `sudo` prompt cancels it.

Ubuntu 24.04 ships Plasma 5, which cannot load the page, so there `gaze-kde` adds
a **Gaze** entry that opens `gaze-gui` instead. Make sure `gaze-gui` is installed
for that entry to work; the one-line installer includes it.

## How the lock screen works

KScreenLocker's greeter starts three PAM services at once for a single unlock:
the interactive `kde` service for the password field, plus two *noninteractive*
slots that run up front for biometrics, `kde-fingerprint` and `kde-smartcard`.
That is the same slot a fingerprint reader uses, and it is why hands-free face
unlock is possible here at all.

Plasma 6.8 and later start only `kde-fingerprint` up front. `kde-smartcard`
becomes an unlock method you pick on the lock screen, which replaces the password
field while it is selected, so it no longer runs hands-free.

`gaze-kde` puts Gaze in one of those slots, inside a marked block:

```
# BEGIN gaze (managed by gaze-kde; remove with `gaze-kde-pam disable`)
-auth       requisite                                    pam_nologin.so
-auth       requisite                                    pam_faillock.so    preauth
-auth       [success=done default=ignore]                pam_gaze.so
# END gaze
```

The leading `-` means a missing module is skipped rather than aborting the stack,
so uninstalling Gaze cannot leave a greeter that accepts input and never answers.
The two gates are explained under [Account locking](#account-locking).

1. The greeter calls that service as soon as the lock screen appears, before you
   touch anything.
2. Gaze claims the camera through `gazed` and verifies your face.
3. On a match, `success=done` ends the stack and the screen unlocks.
4. On anything else, `default=ignore` falls through to the rest of the stack, a
   fingerprint reader if you have one, and the password field carries on waiting
   the whole time.

### Which slot Gaze takes

Normally it is `kde-fingerprint`, whose hint text is the closest thing the lock
screen has to a biometric label.

If a fingerprint reader already owns that file, `gaze-kde` uses `kde-smartcard`
instead. The two slots are the same machinery to KScreenLocker, so nothing is lost
by moving, and it buys real concurrency: `pam_fprintd` blocks for its whole 30
second timeout, so sharing one slot means whichever module runs second is starved.
Gaze would take the first twelve seconds and the reader would only then get a turn.
In separate slots both start at once and the first to match wins.

The cost is cosmetic. Plasma labels that slot "(or scan your smartcard)", which is
wrong for a camera, though Gaze replaces it with a real message the moment there is
something to say. `gaze doctor` reports which slot is in use, and `gaze-kde-pam`
never wires both.

The reader has to actually be there for this to kick in, not merely mentioned:
every distribution's `kde-fingerprint` names `pam_fprintd` whether or not `fprintd`
is present, so the check is for the module on disk and for a device that `fprintd`
reports. A reader that libfprint does not support leaves Gaze in `kde-fingerprint`.

On Plasma 6.8 and later there is only one up-front slot, so Gaze always takes
`kde-fingerprint` and goes in above the reader. Your face is checked first, and
when it does not match, the reader gets its turn in the same unlock. An earlier
`kde-smartcard` setup moves over the next time `gaze-kde-pam enable` runs, which
every `gaze-kde` upgrade does. Until then, `gaze doctor` and `gaze-kde-pam status`
warn that face unlock never starts on its own.

On openSUSE and Gentoo the smartcard slot ships `pam_pkcs11 wait_for_card`, which
blocks with no timeout. Gaze runs above it, so face unlock is unaffected, but after
a face non-match that module goes on holding the slot for the rest of the lock.

### The Face unlock method

Plasma 6.8 also has Face as an unlock method you pick on the lock screen, with a PAM
service of its own, `kde-face`. Gaze stays in `kde-fingerprint` by default, because
that slot needs no click and leaves the password field where it is. Face hides the
password field while it is picked. The lock screen opens on whichever method last
unlocked it, so Face starts by itself after a face unlock, but not after you unlock
with a password.

In return you get a Face button, Gaze's status messages on screen, and a fingerprint
reader that keeps `kde-fingerprint` to itself, so both run at once while Face is
picked.

::: warning Use Plasma 6.8.4 or later
Before 6.8.4, turning Face off again after a face unlock crashes the lock screen
([KDE bug 528042](https://bugs.kde.org/show_bug.cgi?id=528042)). On those versions,
unlock once with your password before you turn Face off.
:::

To switch, move Gaze to `/etc/pam.d/kde-face`, then turn the method on for your own
account:

```bash
sudo gaze-kde-pam enable-face
kwriteconfig6 --file kscreenlockerrc --group Authenticators --key Face true
```

Lock the screen and pick Face. The choice is kept across upgrades. `enable-face` also
takes Gaze out of `kde-fingerprint`, because Plasma runs that slot while Face is picked
and only one of them can have the camera. A `kde-face` file you wrote yourself is left
alone. If you write one, do not copy `kde-smartcard`: on Arch it ends in an optional
`pam_permit.so`, which unlocks the screen when the module above it steps aside.

On NixOS, set [`services.gaze.kde.faceMethod`](/guide/nixos#kde-plasma) instead of
running `enable-face`.

After a miss the lock screen shows "Unlocking failed" and starts Face again. It turns
the method off until the next lock after a few misses in quick succession, or when Gaze
cannot run at all: no enrolled face, `gazed` stopped, or
`require_confirmation_lock_screen` on. Click Password to carry on.

To go back:

```bash
kwriteconfig6 --file kscreenlockerrc --group Authenticators --key Face false
sudo gaze-kde-pam enable --force
```

### One attempt per lock

Before Plasma 6.8, the greeter gives a noninteractive slot a single
authentication per lock: it deliberately ignores biometric failures and only
re-arms everything when a *password* attempt fails. Plasma 6.8 also re-arms the
slot every second while the lock screen UI is visible. Because the daemon stops
looking a few seconds after it loses sight of a face, Gaze keeps retrying
internally for its whole budget rather than giving up on the first empty frame.
Waking the screen and looking up a moment later still unlocks.

From Plasma 6.8.4, the greeter also stops the slot when the UI fades back to the
wallpaper, ten seconds after your last input. It starts the slot again on the next
key press or mouse move. A scan cut off this way just ends, and `gazed` releases
the camera.

A slot that answers `PAM_AUTHINFO_UNAVAIL` is never called again for that lock,
not even after a wrong password. So when Gaze gives up for a reason the next look
could fix (too dark, no face, budget spent), it reports a plain failure in these
slots and stays armed. Only an unreachable daemon or a refused camera retires the
slot.

### Status messages

The lock screen has no handler at all for an *informational* message from a
biometric slot, so anything you need to read ("Face not recognized", "Too dark for
face authentication") is sent as an *error* message, which briefly replaces the
slot's hint label. Gaze still sends one informational message when it starts
looking, even though nothing displays it: that is what tells the greeter this
unlock had a prompt, and without it a face match lands on an extra "Unlock" button
instead of going straight to the desktop.

So nothing on screen says a scan is running; the camera LED is the only sign.
Sending that first message as an error would not help: the hint would shake as if
an attempt had failed, then return to its label while the camera is still looking.

On Plasma 6.8.0 to 6.8.3 the hint label never appears at all
([KDE bug 527171](https://bugs.kde.org/show_bug.cgi?id=527171)), so a failed scan
shows nothing either. Face unlock itself still works. Plasma 6.8.4 brings the label
back.

### Only one Gaze per unlock

On Fedora, Debian, and openSUSE, Gaze installs into the shared authentication
stack (`password-auth` or `common-auth`) that `/etc/pam.d/kde` also includes. Once a
biometric slot runs Gaze, the module stands down in the services that reach it
that way, so a single lock screen does not run face authentication two or three times over
and have those clients fight for one camera. `kde` yields to either slot, and
`kde-smartcard` yields to `kde-fingerprint` if both somehow have a line. On
Plasma 6.8 and later, `kde` does not yield to `kde-smartcard`, which no longer
starts up front.

Removing `gaze-kde` restores the previous behaviour automatically, because the
module decides by reading the slot files at authentication time rather than from
a build flag.

### Account locking

A `success=done` match ends the whole auth stack, so anything below Gaze in the
slot is skipped, including checks that are meant to refuse you. Gaze therefore
goes in **below** the stack's gates rather than at the top, and carries
`pam_nologin` and `pam_faillock preauth` inside its own block for the distributions
that keep those behind an `include` where inserting below them is not possible.
A locked-out or `nologin`-blocked account cannot be unlocked by face.

Where the slot can reach `pam_faillock authfail` (Fedora, through
`substack fingerprint-auth`), Gaze fails the slot outright on a non-match instead
of falling through to it, so looking away a few times cannot spend your login
attempts and lock the account. Gaze never does this in a stack that also serves
the password, where failing outright would deny a correct password whenever the
daemon is down.

Nor does it when a working fingerprint reader shares the slot, since failing
outright would also stop the reader. There a face non-match falls through to the
reader, and only the reader's own failure is counted, exactly as it would be
without Gaze.

::: warning An unrelated upstream bug can still lock you out
On Plasma before 6.7 (and before the 6.5.x and 6.6.x backports), a *successful*
biometric unlock made `pam_unix` in the password service report a failure, so
unlocking repeatedly in quick succession could trip `pam_faillock` and lock the
account. That was fixed in
[kscreenlocker 29d01bf7](https://invent.kde.org/plasma/kscreenlocker/-/commit/29d01bf74958b96b41d1726b5ff6b133a7a0e402),
and it applies to
fingerprint readers exactly as much as to Gaze. `faillock --user "$USER"` shows
what has been recorded, and `faillock --reset` clears it.
:::

## require_confirmation_lock_screen

With `require_confirmation_lock_screen = true`, Gaze returns `PAM_IGNORE` in the
KDE biometric slots (`kde-fingerprint`, `kde-smartcard`) and at the Plasma Login
Manager or SDDM greeter. In `kde-face` it returns `PAM_AUTHINFO_UNAVAIL`, so the lock
screen marks Face as not working. These services cannot present a confirmation prompt,
so Gaze does not scan or silently unlock without the consent you requested.
Use your password instead; `gaze doctor` reports this fallback when the toggle
is enabled for a wired KDE service.

For hands-free face unlock on these surfaces, explicitly disable
`require_confirmation_lock_screen`. For a real confirmation step, use a surface
that supports it, such as a terminal or polkit dialog. Simultaneous mode
(`pam_gaze.so simultaneous`) cannot run in the lock screen's noninteractive slot.

## Login greeter

The login greeter (Plasma Login Manager, or SDDM) is a different program from the
lock screen, and on every version shipping today it starts PAM only when you
submit the login form. So face authentication there is not hands-free: press Enter with the
password field empty and look at the camera.

This behavior comes from the greeter, not from Gaze. For comparison,
**fingerprint readers behave the same way on this screen.** `pam_fprintd` goes
into the same `plasmalogin` or
`sddm` stack, that stack runs on submit, and every distribution's fingerprint
instructions tell you to press Enter on an empty field before you swipe. Neither
method scans before you type, because neither one gets to decide when the greeter
calls PAM.

It is off by default. Turn it on from [System Settings](#system-settings), or run:

```bash
sudo gaze-kde-pam enable-login
```

That inserts Gaze into `/etc/pam.d/plasmalogin` and `/etc/pam.d/sddm`, whichever
exist, after the stack's gate modules (`pam_nologin`, the `user != root` check,
`pam_selinux_permit`) so a face match cannot skip them. Turn it back off with
`sudo gaze-kde-pam disable-login`.

A service counts as existing when it is in `/usr/lib/pam.d` too, which is where
Fedora's `plasma-login-manager` ships `plasmalogin`: nothing appears under
`/etc/pam.d` there until something customises the stack, and PAM falls back to the
vendor copy meanwhile. `enable-login` reads whichever of the two the greeter would
really use, so it neither reports a missing login stack on those systems nor
writes an `/etc` file where there is no block to add.

On Fedora, Debian, and openSUSE, shared authentication stacks may already run
Gaze. `enable-login` adds a managed sequential login entry so KWallet receives
the credential before authentication ends. That entry marks its attempt in PAM;
later Gaze entries in the shared stack stand down during password fallback,
avoiding a second scan. The helper also appends a KWallet session hook after the
distribution's session setup. Re-running it refreshes older managed blocks;
unmanaged custom Gaze entries are left for the administrator to update.

### Hands-free at the greeter

Upstream is fixing this in Plasma Login Manager, not in SDDM. The work is
[plasma-login-manager!185](https://invent.kde.org/plasma/plasma-login-manager/-/merge_requests/185),
which runs password and biometric authentication as two independent helpers: the
biometric one starts as soon as the greeter has a user and a session selected, an
incorrect password does not stop it, and the first method to succeed starts the
session. It installs a dedicated `plasmalogin-fingerprint` PAM service, the exact
counterpart of `kde-fingerprint` on the lock screen.

`enable-login` already handles it. If `plasmalogin-fingerprint` exists, in
`/etc/pam.d` or in the vendor directory, Gaze goes in there, ahead of `pam_fprintd`
for the same reason as on the lock screen, and face authentication then runs before you touch
anything. If it does not exist,
nothing is written and you get the submit-triggered path above. The opt-in is
remembered, so when your distribution ships a Plasma Login Manager carrying that
change, the next `gaze-kde` upgrade wires it up without you running anything.
On NixOS the module cannot see what the greeter supports, so it defines
`plasmalogin-fingerprint` only when you set
[`services.gaze.kde.loginScreenHandsFree`](/guide/nixos#kde-plasma).

Two things stay true even then:

- It scans for a **preselected** user only. PAM needs a username before it can
  verify anyone, so on a greeter configured to ask you to type your username there
  is nobody to scan for until you submit. This is the same constraint Gaze has at
  the GDM login screen.
- Where Gaze is in the `plasmalogin` stack as well, whether directly or through
  `password-auth`, the module stands down there once the up-front service runs it,
  so one submit does not start two scans fighting for the camera.

Nothing here applies to SDDM. Upstream's answer has been that Plasma Login
Manager is where this gets solved.

### Optional TPM-backed KWallet unlock

KWallet normally reuses your login password. After a face login it stays locked
unless you unlock it manually or enroll an optional TPM-protected credential.
This works with `sddm`, `plasmalogin`, and `plasmalogin-fingerprint` in sequential
PAM mode. Lock-screen unlocks do not need or release the wallet password.

On **NixOS**, use [`services.gaze.kde.unlockKwallet`](/guide/nixos#kde-plasma)
instead of the PAM helper below; the module manages the hooks declaratively.

1. Install your distribution's KWallet PAM package providing `pam_kwallet5.so`
   (commonly `kwallet-pam` or `libpam-kwallet5`). Use a password-encrypted
   `kdewallet`; KWallet's PAM integration does not support GPG-encrypted wallets.
2. In `gaze config`, enable TPM template encryption, liveness, and **KWallet
   unlock**. The GUI exposes the same storage toggle. This sets
   `storage.unlock_kwallet = true`; it defaults to `false`.
3. Enroll your wallet password and refresh the login PAM integration:

   ```bash
   gaze keyring --kwallet
   sudo gaze-kde-pam enable-login
   gaze doctor
   ```

The credential is separate from GNOME Keyring enrollment, so the two wallets can
have different passwords. It lives encrypted under `/var/lib/gaze/kwallet` and
is never sent over DBus. After face authentication and liveness succeed, the PAM
module supplies it to KWallet's auth hook; the session hook opens the wallet.

On SELinux systems the greeter's PAM worker is confined and cannot read
`/etc/shadow` or the TPM, both of which the unlock needs. `gaze keyring
--kwallet` loads the `gaze-greeter-keyring` policy module to allow this, and
`sudo gaze doctor` reports it as **Keyring SELinux policy**.
The helper preserves the distribution's password fallback and session setup.
Users without an enrolled credential still log in by face and unlock the wallet
inside their session, without an extra greeter password prompt.

Re-enroll after changing your account or wallet password or resetting the TPM.
An unreadable or invalid stored record requests password fallback. Gaze cannot
validate a wallet password during enrollment or detect a wallet-only password
change: an incorrect or stale password leaves the wallet locked. If you typed a
nonempty password in the greeter, that existing PAM token takes precedence.

```bash
gaze keyring --kwallet --forget          # remove only the KWallet credential
sudo gaze keyring --kwallet --user alice # enroll for another user
```

`gaze clear-user` removes both GNOME Keyring and KWallet records. Simultaneous
and grosshack authentication do not release wallet credentials. The managed KDE
login entry uses sequential mode and prevents a second scan in shared Gaze
stacks during password fallback.

This opt-in makes the wallet accessible to anyone who can pass your face and
liveness checks. It has the same [TPM and biometric security limits as GNOME
Keyring unlock](/guide/gnome#optional-tpm-backed-keyring-unlock).

The handoff follows [KWallet PAM's auth/session implementation](https://github.com/KDE/kwallet-pam/blob/master/pam_kwallet.c).


## Managing it by hand

Use `gaze-kde-pam` to manage Gaze's KDE PAM integration:

```bash
sudo gaze-kde-pam enable         # lock screen
sudo gaze-kde-pam enable-face    # lock screen, as the Plasma 6.8 Face method
sudo gaze-kde-pam disable
sudo gaze-kde-pam enable-login   # login greeter (opt-in)
sudo gaze-kde-pam disable-login
gaze-kde-pam status
```

It edits the slot in place inside a marked block, because on most distributions
that file belongs to `plasma-workspace` and overwriting it would drop your
fingerprint reader. A `pam_gaze` line you added yourself, outside the marked
block, is left alone.

Where a distribution ships the service under `/usr/lib/pam.d` instead of `/etc`
(Arch, Debian, Ubuntu, Fedora and openSUSE all do, for one service or another),
`enable` copies it to `/etc/pam.d` first and edits the copy, because a file in
`/etc` shadows the vendor one and writing a fresh file there would silently drop
whatever the distribution had configured. `disable` deletes that copy again so the
vendor stack becomes authoritative, unless it has been changed since Gaze wrote it,
in which case only the Gaze block goes. Where no such file exists anywhere,
`enable` creates one and `disable` removes it. `enable-login` and `disable-login`
do the same for the greeter's stack, and only make the copy when they have a block
to write.

None of those vendor files are packaged as configuration files, so a later
distribution update produces no `.pacnew` or `.rpmnew` to tell you that your
`/etc` copy has gone stale. `gaze doctor` and `gaze-kde-pam status` compare the
vendor file against what was copied and warn when it has moved on.

`gaze-kde-pam disable` is remembered, so a package upgrade does not quietly turn
face unlock back on. Use `enable --force` to undo it.

## Prerequisites

- `gazed` running (`systemctl status gazed`)
- At least one enrolled face: `gaze add-face default`
- A working camera (test with `gaze test`)

## Cameras at the login greeter

The lock screen runs inside your session, so the camera works there exactly as it
does for `sudo`. The login greeter does not run inside your session: SDDM's and
Plasma Login Manager's greeter accounts have no user session and therefore no
PipeWire, unlike GDM's. That makes no difference to authentication, which always
captures the kernel V4L2 device directly, so `rgb = "primary"` still works at
the greeter.

If your camera is not picked up there, name it explicitly:

```toml
[cameras]
rgb = "usb:046d:085e"   # hex VID:PID from `lsusb`
```

See [Configuration](/guide/configuration) for the full set of camera options.

## Disable

::: code-group

```bash [Debian/Ubuntu]
sudo apt-get remove gaze-kde
```

```bash [Fedora and compatible]
sudo dnf remove gaze-kde
```

```bash [openSUSE Tumbleweed]
sudo zypper remove gaze-kde
```

```bash [Arch]
yay -R gaze-kde-bin
```

:::

## Troubleshooting

- **Face unlock still waits for a password submit.** `kde-fingerprint` is not
  running Gaze. Check the "KDE lock screen" line in `gaze doctor`, then run
  `sudo gaze-kde-pam enable`.
- **`gaze doctor` warns that `kde-fingerprint` runs `pam_gaze.so` in simultaneous mode.**
  That mode waits for a password prompt the greeter can never answer. Use the
  plain `pam_gaze.so` line there instead: edit the line, or delete it and run
  `sudo gaze-kde-pam enable`. Reinstalling `gaze-kde` leaves a line you added alone.
- **Nothing on the lock screen shows Gaze is looking.** That is expected; the lock
  screen discards the start message. On Plasma 6.8.0 to 6.8.3 failures are hidden
  too. See [Status messages](#status-messages).
- **Falls back to the password every time.** Check `systemctl status gazed` and
  `gaze list-faces`. Most often the daemon is not running or the current user
  has no enrolled face.
- **Camera busy.** Another Gaze client (the GUI, or the GNOME extension on a
  mixed install) holds the camera. Close it and retry.
- **The Gaze entry is missing from System Settings.** Restart System Settings;
  it only scans for modules at startup. If it still does not appear, check that
  `gaze-kde` is installed. On Ubuntu 24.04, also check that
  `/usr/share/plasma/systemsettings/externalmodules/gaze-face-unlock.desktop`
  exists and that `gaze-gui` is installed.
- **The camera never comes on at the login greeter.** That path is opt-in; run
  `sudo gaze-kde-pam enable-login`. Remember it only starts when you submit the
  form.
