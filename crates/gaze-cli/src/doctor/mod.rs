// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::selinux::{self, ModuleState};
use console::{Term, style};
use gaze_core::config::{
    CONFIG_PATH, Config, MAX_LIVENESS_MAX_SECONDS, MAX_LIVENESS_THRESHOLD,
    MIN_LIVENESS_MAX_SECONDS, MIN_LIVENESS_THRESHOLD, SecurityField, unknown_config_keys,
};
use gaze_core::dbus::{
    GazeProxy, dbus_error_message, dbus_is_access_denied, dbus_is_file_not_found,
    dbus_is_not_activatable, dbus_is_unknown_method, try_benchmark_from_daemon,
};
use gaze_core::desktop::{
    GDM_DCONF_PROFILE, GDM_FACE_OVERRIDE_PATH, GDM_HOME_DIRS, KDE_FACE_PAM_FILE,
    KDE_SMARTCARD_PAM_FILE, PLASMALOGIN_FACE_PAM_FILE, dconf_bool, dconf_read_with_profile,
    gdm_face_auth_from_dconf, gdm_greeter_config_dirs, gdm_user_db_read,
    kscreenlocker_starts_smartcard_slot,
};
use gaze_security::tpm::TPM_DEVICES;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

mod acceleration;
mod camera;
mod config;
mod daemon;
mod desktop;
mod gnome;
mod keyring;
mod pam;
mod report;

use camera::*;
use config::*;
use daemon::*;
use desktop::*;
use gnome::*;
use keyring::*;
use pam::*;

const DAEMON_TIMEOUT: Duration = Duration::from_secs(5);
const DAEMON_READY_TIMEOUT: Duration = Duration::from_secs(25);
const BENCHMARK_TIMEOUT: Duration = Duration::from_secs(30);
const PAM_MODULES: [&str; 2] = ["pam_gaze.so", "pam_gaze_grosshack.so"];
const GAZE_BUS_NAME: &str = "com.gundulabs.Gaze";
const GNOME_EXTENSION_ID: &str = "gaze@gundulabs.com";
const GNOME_EXTENSION_SCHEMA: &str = "org.gnome.shell.extensions.gaze";
const GNOME_DOCS_URL: &str = "https://gaze.gundulabs.com/guide/gnome";
/// PAM falls back here when `/etc/pam.d` has no such service, and Arch, Debian and
/// openSUSE ship these slots only there, so reading `/etc` alone sees nothing.
const VENDOR_PAM_DIR: &str = "/usr/lib/pam.d";
const POLKIT_PAM_FILE: &str = "/etc/pam.d/polkit-1";
const KDE_LOGIN_GREETER_SERVICES: [&str; 2] = ["sddm", "plasmalogin"];
const ELEVATION_PAM_SERVICE: &str = "sudo";
const PAM_SUDO_OPTOUT_PATH: &str = "/etc/gaze/pam-sudo.optout";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OsFamily {
    Arch,
    Debian,
    Fedora,
    Suse,
}

fn os_family(os_release: &str) -> Option<OsFamily> {
    let field = |name: &str| {
        os_release
            .lines()
            .filter_map(|line| line.split_once('='))
            .find(|(key, _)| key.trim() == name)
            .map(|(_, value)| value.trim().trim_matches(['"', '\'']).to_ascii_lowercase())
            .unwrap_or_default()
    };
    let (id, like) = (field("ID"), field("ID_LIKE"));
    std::iter::once(id.as_str())
        .chain(like.split_whitespace())
        .find_map(|id| match id {
            "arch" | "manjaro" | "omarchy" => Some(OsFamily::Arch),
            "debian" | "ubuntu" => Some(OsFamily::Debian),
            "fedora" | "rhel" | "centos" => Some(OsFamily::Fedora),
            "suse" | "sles" => Some(OsFamily::Suse),
            id if id.starts_with("opensuse") => Some(OsFamily::Suse),
            _ => None,
        })
}

fn read_pam_service(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().or_else(|| {
        let name = path.rsplit('/').next()?;
        fs::read_to_string(format!("{VENDOR_PAM_DIR}/{name}")).ok()
    })
}
const GDM_ENABLED_EXTENSIONS_KEY: &str = "/org/gnome/shell/enabled-extensions";
const GDM_DISABLE_EXTENSIONS_KEY: &str = "/org/gnome/shell/disable-user-extensions";
/// Returns the display-manager account name: `gdm3` on Debian and Ubuntu, `gdm` elsewhere.
const GDM_COMPILED_DB_PATH: &str = "/etc/dconf/db/gdm";
const GDM_GREETER_DCONF_PROFILES: [&str; 2] = [GDM_DCONF_PROFILE, "Debian-gdm"];
const DCONF_PROFILE_DIR: &str = "/etc/dconf/profile";
const VENDOR_DCONF_PROFILE_DIR: &str = "/usr/share/dconf/profile";
const GDM_FACE_PAM_SERVICE: &str = "gdm-face";
const GREETD_PAM_FILE: &str = "/etc/pam.d/greetd";
/// Files that decide what runs as root or who may talk to the daemon. A writable entry here
/// is a path to root, so they are held to the same ownership rule as the PAM stack.
const PRIVILEGED_FILES: [&str; 5] = [
    "/usr/lib/systemd/system/gazed.service",
    "/lib/systemd/system/gazed.service",
    "/etc/dbus-1/system.d/com.gundulabs.Gaze.conf",
    "/usr/share/dbus-1/system.d/com.gundulabs.Gaze.conf",
    "/usr/share/polkit-1/actions/com.gundulabs.gaze.policy",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Pass,
    /// A working feature that the user has turned off. It has no checkmark, but
    /// still includes the steps for enabling it.
    Off,
    Warning,
    Error,
}

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Level::Pass => "pass",
            Level::Off => "off",
            Level::Warning => "warning",
            Level::Error => "error",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    Human,
    Full,
    Json,
    Report,
}

#[derive(Debug)]
struct Check {
    level: Level,
    name: &'static str,
    message: String,
    fix: Option<String>,
}

#[derive(Default)]
struct Report {
    checks: Vec<Check>,
}

impl Report {
    fn push(
        &mut self,
        level: Level,
        name: &'static str,
        message: impl Into<String>,
        fix: Option<impl Into<String>>,
    ) {
        self.checks.push(Check {
            level,
            name,
            message: message.into(),
            fix: fix.map(Into::into),
        });
    }

    fn pass(&mut self, name: &'static str, message: impl Into<String>) {
        self.push(Level::Pass, name, message, None::<String>);
    }

    fn off(&mut self, name: &'static str, message: impl Into<String>, how: impl Into<String>) {
        self.push(Level::Off, name, message, Some(how));
    }

    fn warning(&mut self, name: &'static str, message: impl Into<String>, fix: impl Into<String>) {
        self.push(Level::Warning, name, message, Some(fix));
    }

    fn error(&mut self, name: &'static str, message: impl Into<String>, fix: impl Into<String>) {
        self.push(Level::Error, name, message, Some(fix));
    }

    fn count(&self, level: Level) -> usize {
        self.checks
            .iter()
            .filter(|check| check.level == level)
            .count()
    }

    fn is_healthy(&self) -> bool {
        self.count(Level::Error) == 0
    }

    fn render(&self) -> String {
        self.render_details(true)
    }

    fn render_details(&self, full: bool) -> String {
        let mut out = format!("\n{}\n\n", style("Gaze doctor").cyan().bold());

        let errors = self.count(Level::Error);
        let warnings = self.count(Level::Warning);
        out.push_str(&format!("{errors} error(s), {warnings} warning(s).\n"));
        if !full && errors == 0 && warnings == 0 {
            out.push_str("No setup problems found.\n");
        }
        let mut checks: Vec<_> = self
            .checks
            .iter()
            .filter(|check| full || matches!(check.level, Level::Error | Level::Warning))
            .collect();
        checks.sort_by_key(|check| match check.level {
            Level::Error => 0,
            Level::Warning => 1,
            Level::Off => 2,
            Level::Pass => 3,
        });
        for check in checks {
            let (symbol, label) = match check.level {
                Level::Pass => (style("✓").green().bold(), style(check.name).bold()),
                Level::Off => (style("○").dim().bold(), style(check.name).dim().bold()),
                Level::Warning => (
                    style("!").yellow().bold(),
                    style(check.name).yellow().bold(),
                ),
                Level::Error => (style("✗").red().bold(), style(check.name).red().bold()),
            };
            out.push_str(&format!("  {symbol} {label}: {}\n", check.message));
            if let Some(fix) = &check.fix {
                for line in fix.lines() {
                    out.push_str(&format!("      {}\n", style(line).dim()));
                }
            }
        }

        let passed = self.count(Level::Pass);
        let off = self.count(Level::Off);
        let warnings = self.count(Level::Warning);
        let errors = self.count(Level::Error);
        out.push_str(&format!(
            "\n{} {passed} passed, {off} off, {warnings} warning{}, {errors} error{}\n",
            style("Summary:").bold(),
            if warnings == 1 { "" } else { "s" },
            if errors == 1 { "" } else { "s" }
        ));
        if full && off > 0 {
            out.push_str(&format!(
                "{}\n",
                style("○ marks a working feature you have switched off; the line under it turns it on.")
                    .dim()
            ));
        }
        if !full {
            out.push_str(
                "Run gaze doctor --verbose for every check, including optional features.\n",
            );
        }
        out.push('\n');
        out
    }

    fn print(&self) -> anyhow::Result<()> {
        Term::stdout().write_str(&self.render())?;
        Ok(())
    }

    fn to_json(&self) -> String {
        let checks: Vec<String> = self
            .checks
            .iter()
            .map(|check| {
                format!(
                    "{{\"level\":\"{}\",\"name\":{},\"message\":{},\"fix\":{}}}",
                    check.level.as_str(),
                    crate::json_string(check.name),
                    crate::json_string(&check.message),
                    check
                        .fix
                        .as_deref()
                        .map(crate::json_string)
                        .unwrap_or_else(|| "null".to_string())
                )
            })
            .collect();
        format!(
            "{{\"healthy\":{},\"checks\":[{}]}}",
            self.is_healthy(),
            checks.join(",")
        )
    }
}

pub async fn run(username: &str, benchmark: bool, output: Output) -> anyhow::Result<bool> {
    let mut report = Report::default();
    if matches!(output, Output::Human | Output::Full | Output::Report) {
        eprintln!(
            "Checking Gaze, cameras, and desktop integration… (daemon readiness may take 25 seconds)"
        );
    }

    check_platform(&mut report);
    check_systemd(&mut report);
    let file_config = check_config(&mut report);
    let daemon = connect_daemon(&mut report).await;
    let daemon_config = daemon.as_ref().and_then(|daemon| daemon.config.as_ref());
    if file_config.is_none()
        && let Some(daemon_config) = daemon_config
    {
        for check in config_findings(daemon_config) {
            report.checks.push(check);
        }
    }
    let config = file_config.as_ref().or(daemon_config);
    acceleration::check_acceleration(&mut report, config);
    check_pam(&mut report);
    check_sudo_policy(&mut report, username);
    check_privileged_files(&mut report);
    check_desktop_integration(&mut report);
    check_kde_confirmation(
        &mut report,
        config,
        read_pam_service(KDE_FACE_PAM_FILE).as_deref(),
        read_pam_service(KDE_SMARTCARD_PAM_FILE).as_deref(),
        read_pam_service(PLASMALOGIN_FACE_PAM_FILE).as_deref(),
        &KDE_LOGIN_GREETER_SERVICES
            .into_iter()
            .filter(|service| pam_service_reaches_gaze(service, 2))
            .collect::<Vec<_>>(),
    );
    check_tpm(&mut report, config);
    check_keyring(&mut report, username, config);
    check_kwallet(&mut report, username, config);
    check_greeter_keyring_selinux(&mut report, config);
    check_daemon(
        &mut report,
        username,
        daemon.as_ref().map(|daemon| &daemon.proxy),
        config,
        file_config.is_some(),
        benchmark,
    )
    .await;

    match output {
        Output::Human => Term::stdout().write_str(&report.render_details(false))?,
        Output::Full => report.print()?,
        Output::Json => println!("{}", report.to_json()),
        Output::Report => {
            report.print()?;
            let path = report::write(&report, username)?;
            println!(
                "Wrote {}. Check it, then attach it to a new issue: https://github.com/GunduLabs/gaze/issues/new/choose",
                path.display()
            );
        }
    }
    Ok(report.is_healthy())
}

fn check_platform(report: &mut Report) {
    if std::env::consts::OS != "linux" {
        report.error(
            "Platform",
            format!("{} is not supported", std::env::consts::OS),
            "Run Gaze on Linux.",
        );
        return;
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if gaze_core::cpu::supports_inference() {
            report.pass("CPU", "AVX2 is available");
        } else {
            report.error(
                "CPU",
                gaze_core::cpu::UNSUPPORTED_CPU_MESSAGE,
                gaze_core::cpu::UNSUPPORTED_CPU_FIX,
            );
        }
    }

    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    report.pass(
        "CPU",
        format!(
            "{} does not require the x86 AVX2 check",
            std::env::consts::ARCH
        ),
    );
}

fn command_output(program: &str, args: &[&str]) -> std::io::Result<(bool, String)> {
    command_output_env(program, args, &[])
}

fn command_output_env(
    program: &str,
    args: &[&str],
    env: &[(&str, &OsStr)],
) -> std::io::Result<(bool, String)> {
    let mut command = Command::new(program);
    command.args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output()?;
    let text = if output.stdout.is_empty() {
        String::from_utf8_lossy(&output.stderr)
    } else {
        String::from_utf8_lossy(&output.stdout)
    };
    Ok((output.status.success(), text.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_family_reads_id_and_id_like_instead_of_searching_the_whole_file() {
        let ubuntu = "NAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=debian\nHOME_URL=\"https://www.ubuntu.com/research\"\n";
        assert_eq!(os_family(ubuntu), Some(OsFamily::Debian));
        assert_eq!(
            os_family("ID=pop\nID_LIKE=\"ubuntu debian\"\n"),
            Some(OsFamily::Debian)
        );
        assert_eq!(
            os_family("ID=\"opensuse-leap\"\nID_LIKE=\"suse opensuse\"\n"),
            Some(OsFamily::Suse)
        );
        assert_eq!(
            os_family("ID=endeavouros\nID_LIKE=arch\n"),
            Some(OsFamily::Arch)
        );
        assert_eq!(os_family("ID=void\nVARIANT=\"suse-free archive\"\n"), None);
    }

    #[test]
    fn concise_report_leads_with_problems_and_hides_optional_setup() {
        let mut report = Report::default();
        report.pass("CPU", "ready");
        report.off("Wallet", "off", "optional enrollment command");
        report.warning("Camera", "busy", "Close other camera apps");
        report.error("Service", "failed", "Restart it");
        let concise = report.render_details(false);
        assert!(concise.find("Service").unwrap() < concise.find("Camera").unwrap());
        assert!(!concise.contains("optional enrollment command"));
        assert!(!concise.contains("CPU:"));
        assert!(
            report
                .render_details(true)
                .contains("optional enrollment command")
        );
        assert!(concise.contains("--verbose"));
    }

    #[test]
    fn the_privileged_file_list_covers_every_route_to_root() {
        for needle in [
            "systemd/system/gazed.service",
            "dbus-1/system.d/com.gundulabs.Gaze.conf",
            "polkit-1/actions/com.gundulabs.gaze.policy",
        ] {
            assert!(
                PRIVILEGED_FILES.iter().any(|path| path.contains(needle)),
                "{needle} is not checked"
            );
        }
    }

    #[test]
    fn a_feature_switched_off_is_not_a_checkmark_and_still_says_how_to_turn_it_on() {
        let mut report = Report::default();
        report.off(
            "GDM login face authentication",
            "off",
            "Turn it on: flip the switch.",
        );

        let check = &report.checks[0];
        assert_eq!(check.level, Level::Off);
        assert_ne!(
            check.level,
            Level::Pass,
            "an off feature must not render as a passing check"
        );
        assert!(
            check.fix.is_some(),
            "an off feature always carries the steps that turn it on"
        );
        assert!(
            report.is_healthy(),
            "switching a feature off is a choice, not a failure"
        );
    }

    #[test]
    fn json_output_carries_every_check_and_the_verdict() {
        let mut report = Report::default();
        report.pass("CPU", "AVX2 is available");
        report.error("DBus", "gazed \"down\"", "Run it");
        assert_eq!(
            report.to_json(),
            r#"{"healthy":false,"checks":[{"level":"pass","name":"CPU","message":"AVX2 is available","fix":null},{"level":"error","name":"DBus","message":"gazed \"down\"","fix":"Run it"}]}"#
        );
    }

    #[test]
    fn report_health_depends_on_errors_not_warnings() {
        let mut report = Report::default();
        report.pass("test", "ok");
        report.warning("test", "advisory", "fix");
        assert!(report.is_healthy());
        report.error("test", "broken", "fix");
        assert!(!report.is_healthy());
    }
}
