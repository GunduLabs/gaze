// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::dbus::DaemonState;
use std::path::Path;

pub const DINIT_LOG_PATH: &str = "/var/log/gazed.log";

const DINIT_SERVICE_DIRS: [&str; 5] = [
    "etc/dinit.d",
    "run/dinit.d",
    "usr/local/lib/dinit.d",
    "lib/dinit.d",
    "usr/lib/dinit.d",
];
const DINIT_BOOT_DIRS: [&str; 2] = ["etc/dinit.d/boot.d", "usr/lib/dinit.d/boot.d"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitSystem {
    Systemd,
    Dinit,
}

impl InitSystem {
    pub fn detect() -> Self {
        Self::detect_at(Path::new("/"))
    }

    fn detect_at(root: &Path) -> Self {
        if root.join("run/systemd/system").exists() {
            return Self::Systemd;
        }
        let pid1 = std::fs::read_to_string(root.join("proc/1/comm")).unwrap_or_default();
        if pid1.trim() == "dinit"
            || root.join("dev/dinitctl").exists()
            || root.join("run/dinitctl").exists()
        {
            Self::Dinit
        } else {
            Self::Systemd
        }
    }

    pub fn start(self) -> &'static str {
        match self {
            Self::Systemd => "sudo systemctl start gazed",
            Self::Dinit => "sudo dinitctl start gazed",
        }
    }

    pub fn enable_now(self) -> &'static str {
        match self {
            Self::Systemd => "sudo systemctl enable --now gazed",
            Self::Dinit => "sudo dinitctl enable gazed",
        }
    }

    pub fn restart(self) -> &'static str {
        match self {
            Self::Systemd => "sudo systemctl restart gazed",
            Self::Dinit => "sudo dinitctl restart gazed",
        }
    }

    pub fn status(self, service: &str) -> String {
        match self {
            Self::Systemd => format!("systemctl status {service}"),
            Self::Dinit => format!("sudo dinitctl status {service}"),
        }
    }

    pub fn logs(self, lines: u32) -> String {
        match self {
            Self::Systemd => format!("journalctl -u gazed -n {lines} --no-pager"),
            Self::Dinit => format!("sudo tail -n {lines} {DINIT_LOG_PATH}"),
        }
    }

    pub fn follow_logs(self) -> String {
        match self {
            Self::Systemd => "journalctl -u gazed -f".to_string(),
            Self::Dinit => format!("sudo tail -f {DINIT_LOG_PATH}"),
        }
    }
}

/// dinit's control socket is root-only, so this works from what any user can read: a running
/// gazed process and the service's files. A restart loop shows as starting, never as failed.
pub fn dinit_gazed_state() -> DaemonState {
    dinit_gazed_state_at(Path::new("/"))
}

fn dinit_gazed_state_at(root: &Path) -> DaemonState {
    if gazed_process_running(&root.join("proc")) {
        DaemonState::Starting
    } else if !dinit_gazed_installed_at(root) {
        DaemonState::NotInstalled
    } else if dinit_gazed_enabled_at(root) {
        DaemonState::Stopped
    } else {
        DaemonState::Disabled
    }
}

fn dinit_gazed_installed_at(root: &Path) -> bool {
    DINIT_SERVICE_DIRS
        .iter()
        .any(|dir| root.join(dir).join("gazed").exists())
}

pub fn dinit_gazed_enabled() -> bool {
    dinit_gazed_enabled_at(Path::new("/"))
}

fn dinit_gazed_enabled_at(root: &Path) -> bool {
    DINIT_BOOT_DIRS
        .iter()
        .any(|dir| root.join(dir).join("gazed").symlink_metadata().is_ok())
}

fn gazed_process_running(proc: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(proc) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry.file_name().to_str().is_some_and(|name| {
            name.bytes().all(|b| b.is_ascii_digit())
                && std::fs::read_to_string(entry.path().join("comm"))
                    .is_ok_and(|comm| comm.trim_end() == "gazed")
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(root: &Path, path: &str, contents: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn systemd_wins_whenever_it_is_running() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("run/systemd/system")).unwrap();
        write(root.path(), "proc/1/comm", "dinit\n");
        assert_eq!(InitSystem::detect_at(root.path()), InitSystem::Systemd);
    }

    #[test]
    fn dinit_is_detected_from_pid1_or_its_control_socket() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "proc/1/comm", "dinit\n");
        assert_eq!(InitSystem::detect_at(root.path()), InitSystem::Dinit);

        let root = tempfile::tempdir().unwrap();
        write(root.path(), "dev/dinitctl", "");
        assert_eq!(InitSystem::detect_at(root.path()), InitSystem::Dinit);
    }

    #[test]
    fn unknown_inits_keep_the_systemd_hints() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "proc/1/comm", "runit\n");
        assert_eq!(InitSystem::detect_at(root.path()), InitSystem::Systemd);
    }

    #[test]
    fn dinit_hints_use_dinitctl_and_the_packaged_log_file() {
        let dinit = InitSystem::Dinit;
        assert_eq!(dinit.start(), "sudo dinitctl start gazed");
        assert_eq!(dinit.enable_now(), "sudo dinitctl enable gazed");
        assert_eq!(dinit.logs(50), "sudo tail -n 50 /var/log/gazed.log");
        assert_eq!(
            InitSystem::Systemd.logs(100),
            "journalctl -u gazed -n 100 --no-pager"
        );
    }

    #[test]
    fn the_packaged_dinit_service_logs_where_the_hints_point() {
        let service = include_str!("../../../packaging/dinit/gazed");
        assert!(
            service.contains(&format!("logfile = {DINIT_LOG_PATH}")),
            "packaging/dinit/gazed must log to {DINIT_LOG_PATH}"
        );
        assert!(service.contains("command = /usr/lib/gaze/gazed-dinit"));
    }

    #[test]
    fn dinit_state_follows_the_process_and_the_boot_link() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("proc")).unwrap();
        assert_eq!(dinit_gazed_state_at(root.path()), DaemonState::NotInstalled);

        write(root.path(), "usr/lib/dinit.d/gazed", "type = process\n");
        assert_eq!(dinit_gazed_state_at(root.path()), DaemonState::Disabled);

        fs::create_dir_all(root.path().join("etc/dinit.d/boot.d")).unwrap();
        std::os::unix::fs::symlink(
            "/usr/lib/dinit.d/gazed",
            root.path().join("etc/dinit.d/boot.d/gazed"),
        )
        .unwrap();
        assert_eq!(dinit_gazed_state_at(root.path()), DaemonState::Stopped);

        write(root.path(), "proc/412/comm", "gazed-dinit\n");
        assert_eq!(dinit_gazed_state_at(root.path()), DaemonState::Stopped);
        write(root.path(), "proc/413/comm", "gazed\n");
        assert_eq!(dinit_gazed_state_at(root.path()), DaemonState::Starting);
    }
}
