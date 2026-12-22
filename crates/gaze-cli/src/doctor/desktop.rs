// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

pub(super) fn desktop_name() -> String {
    let from_env = [
        std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
        std::env::var("XDG_SESSION_DESKTOP").unwrap_or_default(),
        std::env::var("DESKTOP_SESSION").unwrap_or_default(),
    ]
    .join(":")
    .to_ascii_lowercase();
    if from_env.chars().any(|c| c != ':') {
        return from_env;
    }
    // `sudo` strips those, so fall back to what is running: otherwise
    // `sudo gaze doctor` silently drops every desktop check.
    desktop_from_processes(owning_uid())
}

pub(super) fn running_as_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

/// The user whose session is being checked: the invoking user under `sudo`.
pub(super) fn owning_uid() -> u32 {
    std::env::var("SUDO_UID")
        .ok()
        .and_then(|uid| uid.parse().ok())
        .unwrap_or_else(|| unsafe { libc::getuid() })
}

pub(super) fn under_sudo() -> bool {
    running_as_root() && owning_uid() != 0
}

fn user_config_home() -> Option<PathBuf> {
    if under_sudo() {
        return nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(owning_uid()))
            .ok()
            .flatten()
            .map(|user| user.dir.join(".config"));
    }
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
}

/// Returns colon-delimited desktop names for `contains` checks.
pub(super) fn desktop_from_processes(uid: u32) -> String {
    use std::os::unix::fs::MetadataExt;

    let Ok(entries) = fs::read_dir("/proc") else {
        return String::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.metadata().is_ok_and(|meta| meta.uid() == uid) {
            continue;
        }
        let Ok(comm) = fs::read_to_string(path.join("comm")) else {
            continue;
        };
        let name = match comm.trim() {
            "plasmashell" | "kwin_wayland" | "kwin_x11" => "kde",
            "gnome-shell" => "gnome",
            "Hyprland" | "hyprland" => "hyprland",
            _ => continue,
        };
        if !found.contains(&name) {
            found.push(name);
        }
    }
    found.join(":")
}

/// Names the exact preferences page and group, making it easier for users to find.
pub(super) fn gnome_prefs_path(group: &str, switch: &str) -> String {
    format!(
        "Open it with `gnome-extensions prefs {GNOME_EXTENSION_ID}` (or the Extensions app, then Gaze), then Behavior -> {group} -> \"{switch}\""
    )
}

/// GNOME Shell scans extension directories when a session starts. If asked to enable
/// an unseen UUID, it drops that UUID the next time it rewrites `enabled-extensions`.
pub(super) fn gnome_extension_enable_steps() -> String {
    format!(
        "1. Reboot, or log out and back in, so GNOME Shell scans the extension.\n\
         2. Run `gnome-extensions enable {GNOME_EXTENSION_ID}`.\n\
         3. Run `gsettings set {GNOME_EXTENSION_SCHEMA} enable-face-authentication true`.\n\
         If step 2 reports that the extension does not exist, Shell has not rescanned yet: reboot and repeat.\n\
         Details: {GNOME_DOCS_URL}"
    )
}

pub(super) fn check_desktop_integration(report: &mut Report) {
    let desktop = desktop_name();
    if desktop.contains("gnome") {
        if under_sudo() {
            report.off(
                "GNOME extension",
                "not checked under sudo, which would read root's GNOME settings instead of yours",
                "Run `gaze doctor` without sudo to check the GNOME extension and its lock-screen setting.",
            );
        } else {
            match command_output("gnome-extensions", &["list", "--enabled"]) {
                Ok((true, output)) if output.lines().any(|line| line.trim() == GNOME_EXTENSION_ID) => {
                    report.pass("GNOME extension", "enabled for the current user");
                }
                Ok((true, _)) if extension_installed() => report.warning(
                    "GNOME extension",
                    "installed, but not enabled for the current user",
                    gnome_extension_enable_steps(),
                ),
                Ok((true, _)) => report.warning(
                    "GNOME extension",
                    "not installed for the current user",
                    format!(
                        "Install the Gaze GNOME extension package (`gaze-gnome-extension`), reboot, then run `gnome-extensions enable {GNOME_EXTENSION_ID}`. See {GNOME_DOCS_URL}"
                    ),
                ),
                Ok((false, message)) => report.warning(
                    "GNOME extension",
                    format!("could not query extensions: {message}"),
                    "Verify GNOME Shell is running and reinstall the Gaze GNOME extension package.",
                ),
                Err(err) => report.warning(
                    "GNOME extension",
                    format!("could not query extensions: {err}"),
                    "Install the Gaze GNOME extension package for lock-screen authentication.",
                ),
            }

            match extension_setting("enable-face-authentication") {
                Ok((true, value)) if value == "true" => {
                    report.pass(
                        "GNOME lock-screen face authentication",
                        "enabled for the current user",
                    );
                }
                Ok((true, _)) => report.off(
                    "GNOME lock-screen face authentication",
                    "off for the current user, so the lock screen only takes your password",
                    format!(
                        "Turn it on: {}.\n\
                         From a terminal: `dconf write /org/gnome/shell/extensions/gaze/enable-face-authentication true`.\n\
                         (`gsettings set {GNOME_EXTENSION_SCHEMA} ...` does the same, but cannot find the schema where it ships inside the extension directory, as on NixOS.)",
                        gnome_prefs_path("Face authentication", "Enable face authentication (lock screen)")
                    ),
                ),
                Ok((false, message)) => report.warning(
                    "GNOME lock-screen face authentication",
                    format!("could not read the extension setting: {message}"),
                    "Reinstall the Gaze GNOME extension package.",
                ),
                Err(err) => report.warning(
                    "GNOME lock-screen face authentication",
                    format!("could not read the extension setting: {err}"),
                    "Reinstall the Gaze GNOME extension package.",
                ),
            }
        }

        let override_exists = Path::new(GDM_FACE_OVERRIDE_PATH).exists();
        let dconf_face_auth = gdm_face_auth_from_dconf();
        report_gdm_face_login(
            report,
            dconf_face_auth,
            override_exists,
            gdm_greeter_readiness,
        );

        if dconf_face_auth == Some(true) || override_exists {
            check_gdm_selinux(report);
        }
    }

    let omarchy = desktop.contains("hyprland")
        && Path::new("/usr/share/omarchy/shell/plugins/lock/manifest.json").exists();
    if omarchy {
        match command_output("gaze-omarchy", &["doctor"]) {
            Ok((true, output)) => report.pass("Omarchy lock", output),
            Ok((false, output)) => report.warning(
                "Omarchy lock",
                output,
                "Run `gaze-omarchy enable` from your unlocked desktop. See https://gaze.gundulabs.com/guide/omarchy",
            ),
            Err(_) => report.warning(
                "Omarchy lock",
                "Gaze Omarchy integration is not installed",
                "Install `gaze-omarchy` (`gaze-omarchy-bin` on Arch), then run `gaze-omarchy enable` without sudo.",
            ),
        }
    }
    if desktop.contains("hyprland") && !omarchy {
        let config_path = user_config_home().map(|home| home.join("hypr/hyprlock.conf"));
        let configured = config_path
            .as_ref()
            .and_then(|path| fs::read_to_string(path).ok())
            .is_some_and(|contents| hyprlock_selects_gaze(&contents));
        if configured {
            report.pass("hyprlock", "configured to use a Gaze PAM service");
        } else {
            report.warning(
                "hyprlock",
                "the current user's hyprlock.conf does not select a Gaze PAM service",
                "Set `module = hyprlock-gaze` in the hyprlock `auth { pam { ... } }` block.",
            );
        }
    }

    if desktop.contains("kde") || desktop.contains("plasma") {
        check_kde_lock_screen(
            report,
            read_pam_service(KDE_FINGERPRINT_PAM_FILE).as_deref(),
            read_pam_service(KDE_SMARTCARD_PAM_FILE).as_deref(),
            read_pam_service(KDE_FACE_PAM_FILE).as_deref(),
            kscreenlocker_face_method(),
            kscreenlocker_starts_smartcard_slot(),
        );
        check_kde_login_greeter(
            report,
            read_pam_service(PLASMALOGIN_FACE_PAM_FILE).as_deref(),
        );
    }
}

/// The greeter checks run however face login was turned on: a hand-edited keyfile or a NixOS
/// option is as easily defeated by GDM's own db as Gaze's override is.
pub(super) fn report_gdm_face_login(
    report: &mut Report,
    dconf_face_auth: Option<bool>,
    override_exists: bool,
    readiness: impl FnOnce(bool) -> GdmGreeterReadiness,
) {
    const CHECK: &str = "GDM login face authentication";
    if dconf_face_auth == Some(false) && override_exists {
        report.warning(
            CHECK,
            format!(
                "{GDM_FACE_OVERRIDE_PATH} enables it, but the compiled GDM dconf database still reports it disabled"
            ),
            "Run `sudo dconf update`, then restart GDM (or reboot).",
        );
        return;
    }
    if dconf_face_auth != Some(true) && !override_exists {
        report.off(
            CHECK,
            "off, so the login screen only takes your password (the lock screen is a separate switch)",
            format!(
                "Turn it on: {}, then reboot. It asks for admin authorization and writes {GDM_FACE_OVERRIDE_PATH} for you.\n\
                 By hand: put `enable-face-authentication=true` under `[org/gnome/shell/extensions/gaze]` in {GDM_FACE_OVERRIDE_PATH}, run `sudo dconf update`, then reboot.\n\
                 Details: {GNOME_DOCS_URL}#optional-enable-face-at-gdm-login",
                gnome_prefs_path("GDM login screen", "Enable face authentication at GDM login")
            ),
        );
        return;
    }

    let enabled_by = if override_exists {
        format!("enabled system-wide via {GDM_FACE_OVERRIDE_PATH}")
    } else {
        "enabled in the GDM dconf profile by your system configuration, not by Gaze (on NixOS, `services.gaze.gnome.gdmFaceLogin`)".to_string()
    };
    let clear_greeter_db = |path: &Path| {
        format!(
            "{} holds that key and outranks every keyfile under /etc/dconf/db/gdm.d, so it has to be cleared there:\n\
             sudo rm -f {}\n\
             Then reboot. GDM writes the file again with its own defaults.",
            path.display(),
            path.display()
        )
    };
    match readiness(override_exists) {
        GdmGreeterReadiness::Ready if override_exists => report.pass(
            CHECK,
            format!(
                "{enabled_by}; toggle it under Behavior -> GDM login screen in `gnome-extensions prefs {GNOME_EXTENSION_ID}`"
            ),
        ),
        GdmGreeterReadiness::Ready => report.pass(CHECK, enabled_by),
        GdmGreeterReadiness::ProfileMissingSystemDb(profile) => report.error(
            CHECK,
            format!(
                "{GDM_FACE_OVERRIDE_PATH} exists, but the greeter's dconf profile {profile} does not list `system-db:{GDM_DCONF_PROFILE}`, so GDM never reads it"
            ),
            format!(
                "Reinstall the Gaze GNOME extension package, or add a `system-db:{GDM_DCONF_PROFILE}` line after `user-db:user` in {profile} (copying it from {VENDOR_DCONF_PROFILE_DIR} first if it does not exist), run `sudo dconf update`, then reboot."
            ),
        ),
        GdmGreeterReadiness::CompiledDbMissing => report.error(
            CHECK,
            format!(
                "{GDM_FACE_OVERRIDE_PATH} exists, but the compiled database {GDM_COMPILED_DB_PATH} does not"
            ),
            "Run `sudo dconf update`, then reboot.",
        ),
        GdmGreeterReadiness::ExtensionNotEnabled(source) => report.error(
            CHECK,
            format!(
                "{enabled_by}, but the greeter does not enable {GNOME_EXTENSION_ID}, so the login screen never starts the {GDM_FACE_PAM_SERVICE} PAM service"
            ),
            match source {
                Some(path) => clear_greeter_db(path.as_path()),
                None => "Reinstall the Gaze GNOME extension package, run `sudo dconf update`, then reboot.".to_string(),
            },
        ),
        GdmGreeterReadiness::ExtensionsDisabled(source) => report.error(
            CHECK,
            format!(
                "{enabled_by}, but the greeter resolves `org.gnome.shell disable-user-extensions` to true, which switches off every GNOME Shell extension at the login screen, {GNOME_EXTENSION_ID} included"
            ),
            match source {
                Some(path) => clear_greeter_db(path.as_path()),
                None => format!(
                    "Put `disable-user-extensions=false` under `[org/gnome/shell]` in {GDM_FACE_OVERRIDE_PATH}, run `sudo dconf update`, then reboot."
                ),
            },
        ),
        GdmGreeterReadiness::NeedsRoot => report.warning(
            CHECK,
            format!(
                "{enabled_by}, but GDM's own dconf database could not be read without root, and it can switch off every extension at the login screen"
            ),
            "Run `sudo gaze doctor` to check the greeter's settings.",
        ),
        GdmGreeterReadiness::Unverifiable(why) => report.warning(
            CHECK,
            format!("{enabled_by}, but the greeter configuration could not be verified: {why}"),
            "Install the `dconf` command-line tool and re-run `gaze doctor`.",
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KdeLockStatus {
    Wired,
    /// Simultaneous mode waits for a response that this slot cannot provide.
    Grosshack,
    NotWired,
    /// KScreenLocker has no biometric slot configured at all.
    NoService,
}

pub(super) fn slot_status(slot: Option<&str>) -> KdeLockStatus {
    let Some(contents) = slot else {
        return KdeLockStatus::NoService;
    };
    let auth_lines = || {
        contents.lines().filter(|line| {
            matches!(
                line.split('#')
                    .next()
                    .unwrap_or_default()
                    .split_whitespace()
                    .next(),
                // `-auth` is what the helper writes: a missing module is then
                // skipped instead of aborting the greeter's stack.
                Some("auth") | Some("-auth")
            )
        })
    };
    if auth_lines().any(|line| {
        line.contains("pam_gaze_grosshack.so")
            || (pam_line_has_reference(line)
                && line.split_whitespace().any(|tok| tok == "simultaneous"))
    }) {
        return KdeLockStatus::Grosshack;
    }
    if auth_lines().any(pam_line_has_reference) {
        return KdeLockStatus::Wired;
    }
    KdeLockStatus::NotWired
}

/// Reports the slot with the most useful status. Either slot is sufficient when it
/// is wired to start Gaze before the user submits anything.
pub(super) fn kde_lock_status(
    kde_fingerprint: Option<&str>,
    kde_smartcard: Option<&str>,
) -> (KdeLockStatus, &'static str) {
    let slots = [
        (KDE_FINGERPRINT_PAM_FILE, slot_status(kde_fingerprint)),
        (KDE_SMARTCARD_PAM_FILE, slot_status(kde_smartcard)),
    ];
    for wanted in [
        KdeLockStatus::Wired,
        KdeLockStatus::Grosshack,
        KdeLockStatus::NotWired,
    ] {
        if let Some((file, status)) = slots.iter().find(|(_, status)| *status == wanted) {
            return (*status, file);
        }
    }
    (KdeLockStatus::NoService, KDE_FINGERPRINT_PAM_FILE)
}

pub(super) fn check_kde_lock_screen(
    report: &mut Report,
    kde_fingerprint: Option<&str>,
    kde_smartcard: Option<&str>,
    kde_face: Option<&str>,
    face_method_on: bool,
    smartcard_up_front: bool,
) {
    const NAME: &str = "KDE lock screen";
    let face_method = slot_status(kde_face);
    let (status, file) = if smartcard_up_front {
        kde_lock_status(kde_fingerprint, kde_smartcard)
    } else {
        kde_lock_status(kde_fingerprint, None)
    };
    if face_method == KdeLockStatus::Grosshack {
        report.warning(
            NAME,
            "kde-face runs pam_gaze.so in simultaneous mode, which cannot prompt there, so Plasma marks the Face method as not working",
            format!("Use the sequential line from the KDE guide in {KDE_FACE_PAM_FILE}: `-auth [success=done default=die] pam_gaze.so`."),
        );
        return;
    }
    if face_method == KdeLockStatus::Wired && smartcard_up_front && status != KdeLockStatus::Wired {
        report.warning(
            NAME,
            "kde-face runs Gaze, but only Plasma 6.8 and later have a Face unlock method, so face unlock never starts",
            "Run `sudo gaze-kde-pam enable --force`, which uses a slot this Plasma starts.",
        );
        return;
    }
    if face_method == KdeLockStatus::Wired && !smartcard_up_front {
        if status == KdeLockStatus::Wired {
            report.warning(
                NAME,
                "kde-face and kde-fingerprint both run Gaze, and Plasma starts both while Face is picked, so one is refused the camera and stops for the rest of the lock",
                format!("Keep one: run `sudo gaze-kde-pam enable-face` to use the Face method, or remove Gaze from {KDE_FACE_PAM_FILE}."),
            );
        } else if !face_method_on {
            report.warning(
                NAME,
                "kde-face runs Gaze, but the Face unlock method is not turned on, so the lock screen never offers it",
                "Run `kwriteconfig6 --file kscreenlockerrc --group Authenticators --key Face true` without sudo.",
            );
        } else {
            report.pass(
                NAME,
                "kde-face runs Gaze, so face unlock starts once Face is picked as the unlock method",
            );
        }
        return;
    }
    if status != KdeLockStatus::Wired
        && !smartcard_up_front
        && slot_status(kde_smartcard) == KdeLockStatus::Wired
    {
        report.warning(
            NAME,
            "kde-smartcard runs Gaze, but Plasma 6.8 and later only start that slot once it is picked as the unlock method, so face unlock never starts on its own",
            "Run `sudo gaze-kde-pam enable`, which moves Gaze to kde-fingerprint.",
        );
        return;
    }
    let slot = file.trim_start_matches("/etc/pam.d/");
    match status {
        KdeLockStatus::Wired => report.pass(
            NAME,
            format!(
                "{slot} runs Gaze, so face unlock starts on its own next to the password field"
            ),
        ),
        KdeLockStatus::Grosshack => report.warning(
            NAME,
            format!("{slot} runs pam_gaze.so in simultaneous mode, which waits for a password prompt that KScreenLocker can never answer"),
            format!("Use sequential mode there: replace it with `-auth [success=done default=ignore] pam_gaze.so` in {file}, or reinstall gaze-kde."),
        ),
        KdeLockStatus::NotWired => report.warning(
            NAME,
            format!("{file} does not run Gaze, so face authentication only starts after you submit the password field"),
            "Install the gaze-kde package, or run `sudo gaze-kde-pam enable`.",
        ),
        KdeLockStatus::NoService => report.warning(
            NAME,
            format!("{file} does not exist, so KScreenLocker has no biometric slot to start"),
            "Install the gaze-kde package, or run `sudo gaze-kde-pam enable`, which creates it.",
        ),
    }
}

fn kscreenlocker_face_method() -> bool {
    [user_config_home(), Some(PathBuf::from("/etc/xdg"))]
        .into_iter()
        .flatten()
        .filter_map(|dir| fs::read_to_string(dir.join("kscreenlockerrc")).ok())
        .find_map(|contents| kscreenlockerrc_face(&contents))
        .unwrap_or(false)
}

fn kscreenlockerrc_face(contents: &str) -> Option<bool> {
    let mut in_group = false;
    let mut face = None;
    for line in contents.lines().map(str::trim) {
        if line.starts_with('[') {
            in_group = matches!(line, "[Authenticators]" | "[Authenticators][$i]");
        } else if in_group
            && let Some((key, value)) = line.split_once('=')
            && matches!(key.trim(), "Face" | "Face[$i]")
        {
            face = Some(matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "true" | "on" | "yes" | "1"
            ));
        }
    }
    face
}

/// Pre-submit scanning requires a separate biometric service.
/// Otherwise, face authentication starts on submission, like a fingerprint reader.
pub(super) fn check_kde_login_greeter(report: &mut Report, plasmalogin_face: Option<&str>) {
    const NAME: &str = "KDE login greeter";
    match plasmalogin_face {
        None => report.pass(
            NAME,
            "no up-front biometric service upstream, so face authentication runs when you submit the login form (press Enter on an empty password field)",
        ),
        Some(contents) if slot_status(Some(contents)) == KdeLockStatus::Wired => report.pass(
            NAME,
            "plasmalogin-fingerprint runs Gaze, so face authentication starts as soon as the greeter shows your user",
        ),
        Some(_) => report.warning(
            NAME,
            format!("{PLASMALOGIN_FACE_PAM_FILE} exists but does not run Gaze, so face authentication at the greeter waits for you to submit the form"),
            "Run `sudo gaze-kde-pam enable-login` to scan before you type.",
        ),
    }
}

/// KDE slots and login forms cannot answer a confirmation prompt.
/// With confirmation required, PAM ignores Gaze and leaves password authentication available.
pub(super) fn check_kde_confirmation(
    report: &mut Report,
    config: Option<&Config>,
    kde_fingerprint: Option<&str>,
    kde_smartcard: Option<&str>,
    kde_face: Option<&str>,
    plasmalogin_face: Option<&str>,
    login_greeters: &[&str],
) {
    const NAME: &str = "KDE confirmation";
    let Some(config) = config else {
        return;
    };
    if !config.auth.require_confirmation_lock_screen {
        return;
    }
    let mut blocked = Vec::new();
    if slot_status(kde_fingerprint) == KdeLockStatus::Wired {
        blocked.push(KDE_FINGERPRINT_PAM_FILE.trim_start_matches("/etc/pam.d/"));
    }
    if slot_status(kde_smartcard) == KdeLockStatus::Wired {
        blocked.push(KDE_SMARTCARD_PAM_FILE.trim_start_matches("/etc/pam.d/"));
    }
    if slot_status(kde_face) == KdeLockStatus::Wired {
        blocked.push(KDE_FACE_PAM_FILE.trim_start_matches("/etc/pam.d/"));
    }
    if plasmalogin_face.is_some_and(|contents| slot_status(Some(contents)) == KdeLockStatus::Wired)
    {
        blocked.push(PLASMALOGIN_FACE_PAM_FILE.trim_start_matches("/etc/pam.d/"));
    }
    blocked.extend_from_slice(login_greeters);
    if blocked.is_empty() {
        return;
    }
    report.warning(
        NAME,
        format!(
            "require_confirmation_lock_screen is on, but {} cannot be prompted, so Gaze returns PAM_IGNORE and requires password fallback there",
            blocked.join(", ")
        ),
        "Use your password or a surface that can present confirmation (sudo with a TTY, polkit, GNOME). Disable the toggle only if face authentication without confirmation is intentional. See the KDE guide.",
    );
}

pub(super) fn hyprlock_selects_gaze(contents: &str) -> bool {
    contents.lines().any(|line| {
        let line = line.split('#').next().unwrap_or_default();
        let Some((key, value)) = line.split_once('=') else {
            return false;
        };
        matches!(key.trim(), "module" | "pam_module") && value.trim().starts_with("hyprlock-gaze")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hyprlock_modern_pam_module_key_is_detected() {
        let contents = "auth {\n    pam {\n        module = hyprlock-gaze\n    }\n}\n";
        assert!(hyprlock_selects_gaze(contents));
    }

    #[test]
    fn hyprlock_legacy_pam_module_key_is_detected() {
        let contents = "general {\n    pam_module = hyprlock-gaze-simultaneous\n}\n";
        assert!(hyprlock_selects_gaze(contents));
    }

    #[test]
    fn hyprlock_without_gaze_is_not_detected() {
        let contents = "auth {\n    pam {\n        module = hyprlock\n    }\n}\n";
        assert!(!hyprlock_selects_gaze(contents));
    }

    #[test]
    fn hyprlock_commented_out_module_is_not_detected() {
        let contents = "auth {\n    pam {\n        # module = hyprlock-gaze\n    }\n}\n";
        assert!(!hyprlock_selects_gaze(contents));
    }

    #[test]
    fn slot_status_reads_the_auth_stack() {
        assert_eq!(
            slot_status(Some(
                "#%PAM-1.0\nauth        [success=done default=ignore]                pam_gaze.so"
            )),
            KdeLockStatus::Wired
        );
        assert_eq!(
            slot_status(Some(
                "auth required pam_fprintd.so\nauth sufficient pam_gaze.so"
            )),
            KdeLockStatus::Wired
        );
        assert_eq!(
            slot_status(Some("auth sufficient pam_gaze.so simultaneous")),
            KdeLockStatus::Grosshack
        );
        assert_eq!(
            slot_status(Some("auth sufficient pam_gaze_grosshack.so")),
            KdeLockStatus::Grosshack
        );
        assert_eq!(
            slot_status(Some(
                "auth required pam_fprintd.so\nauth required pam_deny.so"
            )),
            KdeLockStatus::NotWired
        );
        assert_eq!(
            slot_status(Some("# auth sufficient pam_gaze.so")),
            KdeLockStatus::NotWired
        );
        assert_eq!(
            slot_status(Some("session optional pam_gaze.so")),
            KdeLockStatus::NotWired
        );
        assert_eq!(slot_status(None), KdeLockStatus::NoService);

        // What gaze-kde-pam actually writes: `-` so a missing module is skipped.
        assert_eq!(
            slot_status(Some(
                "-auth       [success=done default=ignore]                pam_gaze.so"
            )),
            KdeLockStatus::Wired,
            "the reported state must match the line the helper installs"
        );
    }

    #[test]
    fn either_biometric_slot_counts_as_wired() {
        let reader = Some("auth required pam_fprintd.so");
        let gaze = Some("auth [success=done default=ignore] pam_gaze.so");

        assert_eq!(
            kde_lock_status(gaze, reader),
            (KdeLockStatus::Wired, KDE_FINGERPRINT_PAM_FILE)
        );
        assert_eq!(
            kde_lock_status(reader, gaze),
            (KdeLockStatus::Wired, KDE_SMARTCARD_PAM_FILE),
            "the smartcard slot is a first-class home for Gaze"
        );
        assert_eq!(
            kde_lock_status(reader, None),
            (KdeLockStatus::NotWired, KDE_FINGERPRINT_PAM_FILE)
        );
        assert_eq!(
            kde_lock_status(None, None),
            (KdeLockStatus::NoService, KDE_FINGERPRINT_PAM_FILE)
        );
        assert_eq!(
            kde_lock_status(Some("auth sufficient pam_gaze_grosshack.so"), reader),
            (KdeLockStatus::Grosshack, KDE_FINGERPRINT_PAM_FILE),
            "a deadlocking module must be reported over a merely unwired slot"
        );
    }

    #[test]
    fn kde_lock_screen_check_warns_unless_the_plain_module_is_wired() {
        let level = |fingerprint: Option<&str>, smartcard: Option<&str>| {
            let mut report = Report::default();
            check_kde_lock_screen(&mut report, fingerprint, smartcard, None, false, true);
            report
                .checks
                .iter()
                .find(|check| check.name == "KDE lock screen")
                .map(|check| check.level)
                .expect("the KDE lock screen check always reports")
        };

        assert_eq!(
            level(Some("auth sufficient pam_gaze.so"), None),
            Level::Pass
        );
        assert_eq!(
            level(
                Some("auth required pam_fprintd.so"),
                Some("auth sufficient pam_gaze.so")
            ),
            Level::Pass
        );
        assert_eq!(
            level(Some("auth sufficient pam_gaze.so simultaneous"), None),
            Level::Warning
        );
        assert_eq!(
            level(Some("auth sufficient pam_gaze_grosshack.so"), None),
            Level::Warning
        );
        assert_eq!(
            level(Some("auth required pam_fprintd.so"), None),
            Level::Warning
        );
        assert_eq!(level(None, None), Level::Warning);
    }

    #[test]
    fn plasma_68_never_counts_the_smartcard_slot_as_wired() {
        let check = |fingerprint: Option<&str>, smartcard: Option<&str>| {
            let mut report = Report::default();
            check_kde_lock_screen(&mut report, fingerprint, smartcard, None, false, false);
            report
                .checks
                .into_iter()
                .find(|check| check.name == "KDE lock screen")
                .map(|check| (check.level, check.message))
                .expect("the KDE lock screen check always reports")
        };
        let reader = Some("auth required pam_fprintd.so");
        let gaze = Some("auth [success=done default=ignore] pam_gaze.so");

        let (level, message) = check(reader, gaze);
        assert_eq!(level, Level::Warning);
        assert!(message.contains("kde-smartcard"), "{message}");
        assert!(message.contains("6.8"), "{message}");

        assert_eq!(check(gaze, gaze).0, Level::Pass);
        assert_eq!(check(gaze, None).0, Level::Pass);
        let (level, message) = check(reader, None);
        assert_eq!(level, Level::Warning);
        assert!(message.contains("kde-fingerprint"), "{message}");
    }

    #[test]
    fn the_kde_face_method_is_reported_unless_the_fingerprint_slot_competes() {
        let check = |fingerprint: Option<&str>, face: Option<&str>, smartcard_up_front: bool| {
            let mut report = Report::default();
            check_kde_lock_screen(
                &mut report,
                fingerprint,
                None,
                face,
                true,
                smartcard_up_front,
            );
            assert_eq!(report.checks.len(), 1);
            let check = report.checks.remove(0);
            (check.level, check.message)
        };
        let reader = Some("auth required pam_fprintd.so");
        let gaze = Some("-auth [success=done default=die] pam_gaze.so");

        let (level, message) = check(reader, gaze, false);
        assert_eq!(level, Level::Pass);
        assert!(message.contains("kde-face"), "{message}");

        let mut report = Report::default();
        check_kde_lock_screen(&mut report, reader, None, gaze, false, false);
        assert_eq!(report.checks[0].level, Level::Warning);
        assert!(report.checks[0].message.contains("not turned on"));

        let (level, message) = check(gaze, gaze, false);
        assert_eq!(level, Level::Warning);
        assert!(message.contains("both run Gaze"), "{message}");

        let (level, message) = check(reader, gaze, true);
        assert_eq!(level, Level::Warning);
        assert!(message.contains("6.8"), "{message}");
        assert_eq!(check(gaze, gaze, true).0, Level::Pass);

        let (level, message) = check(
            reader,
            Some("auth sufficient pam_gaze.so simultaneous"),
            false,
        );
        assert_eq!(level, Level::Warning);
        assert!(message.contains("simultaneous"), "{message}");
    }

    #[test]
    fn the_face_switch_is_read_from_its_own_group_only() {
        for (contents, expected) in [
            ("[Authenticators]\nFace=true\n", Some(true)),
            (
                "[Daemon]\nTimeout=5\n\n[Authenticators][$i]\nFace = 1",
                Some(true),
            ),
            ("[Authenticators]\nFace=false", Some(false)),
            ("[Authenticators]\nFingerprint=true", None),
            ("[Greeter]\nFace=true", None),
            ("", None),
        ] {
            assert_eq!(kscreenlockerrc_face(contents), expected, "{contents:?}");
        }
    }

    #[test]
    fn the_kde_face_method_is_named_when_confirmation_blocks_it() {
        let mut config = Config::default();
        config.auth.require_confirmation_lock_screen = true;
        let mut report = Report::default();
        check_kde_confirmation(
            &mut report,
            Some(&config),
            None,
            None,
            Some("auth sufficient pam_gaze.so"),
            None,
            &[],
        );
        assert_eq!(report.checks.len(), 1);
        assert!(report.checks[0].message.contains("kde-face"));
    }

    #[test]
    fn kde_confirmation_fallback_is_reported_when_the_toggle_is_on_and_a_slot_is_wired() {
        let check = |confirmation: bool,
                     fingerprint: Option<&str>,
                     smartcard: Option<&str>,
                     face: Option<&str>,
                     greeters: &[&str]| {
            let mut config = Config::default();
            config.auth.require_confirmation_lock_screen = confirmation;
            let mut report = Report::default();
            check_kde_confirmation(
                &mut report,
                Some(&config),
                fingerprint,
                smartcard,
                None,
                face,
                greeters,
            );
            report
                .checks
                .iter()
                .find(|check| check.name == "KDE confirmation")
                .map(|check| (check.level, check.message.clone()))
        };

        // Off means nothing to say, even when a slot is wired.
        assert!(check(false, Some("auth sufficient pam_gaze.so"), None, None, &[]).is_none());
        assert!(check(false, None, None, None, &["plasmalogin"]).is_none());
        // On with nothing wired means there is no affected service.
        assert!(check(true, None, None, None, &[]).is_none());
        assert!(check(true, Some("auth required pam_fprintd.so"), None, None, &[]).is_none());

        let (level, message) = check(true, Some("auth sufficient pam_gaze.so"), None, None, &[])
            .expect("a wired slot with confirmation on must warn");
        assert_eq!(level, Level::Warning);
        assert!(message.contains("kde-fingerprint"), "{message}");
        assert!(message.contains("PAM_IGNORE"), "{message}");
        assert!(message.contains("password fallback"), "{message}");
        assert!(
            message.contains("require_confirmation_lock_screen"),
            "{message}"
        );

        let (_, message) = check(
            true,
            None,
            Some("auth sufficient pam_gaze.so"),
            Some("auth sufficient pam_gaze.so"),
            &[],
        )
        .expect("both smartcard and greeter slots must warn");
        assert!(message.contains("kde-smartcard"), "{message}");
        assert!(message.contains("plasmalogin-fingerprint"), "{message}");

        let (_, message) = check(true, None, None, None, &["sddm", "plasmalogin"])
            .expect("a login greeter reaching Gaze must warn");
        assert!(message.contains("sddm, plasmalogin"), "{message}");
    }

    #[test]
    fn login_greeter_check_only_complains_about_an_unused_slot() {
        let level = |contents: Option<&str>| {
            let mut report = Report::default();
            check_kde_login_greeter(&mut report, contents);
            report
                .checks
                .iter()
                .find(|check| check.name == "KDE login greeter")
                .map(|check| check.level)
                .expect("the KDE login greeter check always reports")
        };

        // Nothing to wire is the normal state today, not a problem to fix.
        assert_eq!(level(None), Level::Pass);
        assert_eq!(level(Some("auth sufficient pam_gaze.so")), Level::Pass);
        assert_eq!(level(Some("auth required pam_fprintd.so")), Level::Warning);
    }

    fn gdm_face_login(
        dconf_face_auth: Option<bool>,
        override_exists: bool,
        readiness: GdmGreeterReadiness,
    ) -> (Level, String, String) {
        let mut report = Report::default();
        report_gdm_face_login(&mut report, dconf_face_auth, override_exists, |_| readiness);
        let check = report
            .checks
            .into_iter()
            .find(|check| check.name == "GDM login face authentication")
            .expect("the GDM login check always reports");
        (check.level, check.message, check.fix.unwrap_or_default())
    }

    #[test]
    fn face_login_enabled_outside_gaze_still_runs_the_greeter_checks() {
        // #1024: enabled by hand in 00-gaze-defaults, with GDM's own seat db turning every
        // extension off. Skipping the greeter checks reported this as a pass.
        let seat_db = PathBuf::from("/var/lib/gdm/seat0/config/dconf/user");
        let (level, message, fix) = gdm_face_login(
            Some(true),
            false,
            GdmGreeterReadiness::ExtensionsDisabled(Some(seat_db)),
        );
        assert_eq!(level, Level::Error);
        assert!(message.contains("disable-user-extensions"), "{message}");
        assert!(
            fix.contains("sudo rm -f /var/lib/gdm/seat0/config/dconf/user"),
            "{fix}"
        );

        let (level, message, _) = gdm_face_login(Some(true), false, GdmGreeterReadiness::Ready);
        assert_eq!(level, Level::Pass);
        assert!(message.contains("not by Gaze"), "{message}");
    }

    #[test]
    fn only_the_gaze_override_gets_the_override_checks() {
        let mut asked = None;
        let mut report = Report::default();
        report_gdm_face_login(&mut report, Some(true), false, |gaze_override| {
            asked = Some(gaze_override);
            GdmGreeterReadiness::Ready
        });
        assert_eq!(
            asked,
            Some(false),
            "a profile Gaze did not write must not be held to `system-db:gdm`"
        );

        let mut report = Report::default();
        report_gdm_face_login(&mut report, None, true, |gaze_override| {
            asked = Some(gaze_override);
            GdmGreeterReadiness::Ready
        });
        assert_eq!(asked, Some(true));
    }

    #[test]
    fn an_unreadable_greeter_db_is_never_a_pass() {
        let (level, message, fix) =
            gdm_face_login(Some(true), true, GdmGreeterReadiness::NeedsRoot);
        assert_eq!(level, Level::Warning);
        assert!(message.contains("without root"), "{message}");
        assert!(fix.contains("sudo gaze doctor"), "{fix}");
    }

    #[test]
    fn face_login_off_skips_the_greeter_checks() {
        let mut report = Report::default();
        report_gdm_face_login(&mut report, Some(false), false, |_| {
            panic!("the greeter is not checked while face login is off")
        });
        assert_eq!(report.checks[0].level, Level::Off);

        let (level, _, _) = gdm_face_login(Some(false), true, GdmGreeterReadiness::Ready);
        assert_eq!(
            level,
            Level::Warning,
            "a stale compiled db is its own warning"
        );
    }
}
