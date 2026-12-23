// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;

const JOURNAL_LINES: &str = "200";
const OS_RELEASE_PATH: &str = "/etc/os-release";

/// Names that also turn up in a report as ordinary words. Replacing them everywhere would mangle
/// the text and give the name away, so they are only hidden where they are used as a name.
const COMMON_WORDS: [&str; 35] = [
    "an", "as", "at", "be", "by", "do", "gaze", "gazed", "go", "id", "if", "in", "ir", "is", "it",
    "linux", "me", "ms", "my", "no", "of", "ok", "on", "or", "pc", "pm", "so", "tcp", "to", "tpm",
    "tty", "up", "us", "usb", "we",
];
const USER_CUES: [&str; 14] = [
    "account",
    "authenticates",
    "but",
    "for",
    "home",
    "media",
    "of",
    "reaches",
    "sudo_user",
    "user",
    "username",
    "users",
    "whether",
    "-u",
];
const HOST_CUES: [&str; 4] = ["_hostname", "host", "hostname", "nodename"];

pub(super) fn write(report: &Report, username: &str) -> anyhow::Result<PathBuf> {
    let mut out = Vec::new();
    section(
        &mut out,
        "gaze doctor",
        &console::strip_ansi_codes(&report.render()),
    );
    section(&mut out, "gaze version", env!("CARGO_PKG_VERSION"));
    let os_release =
        fs::read_to_string(OS_RELEASE_PATH).unwrap_or_else(|e| format!("unreadable: {e}"));
    section(&mut out, OS_RELEASE_PATH, &os_release);
    section(&mut out, "kernel", &run("uname", &["-srm"]));
    section(&mut out, "desktop session", &desktop_session());
    section(&mut out, "installed Gaze packages", &installed_packages());
    section(&mut out, "PAM lines that mention Gaze", &pam_lines());
    match InitSystem::detect() {
        InitSystem::Systemd => {
            section(
                &mut out,
                "gazed service",
                &run("systemctl", &["status", "gazed", "--no-pager", "--lines=0"]),
            );
            section(
                &mut out,
                "gazed journal",
                &run(
                    "journalctl",
                    &[
                        "-u",
                        "gazed",
                        "-n",
                        JOURNAL_LINES,
                        "--no-pager",
                        "-o",
                        "short-iso",
                    ],
                ),
            );
        }
        InitSystem::Dinit => {
            section(
                &mut out,
                "gazed service",
                &run("dinitctl", &["--system", "status", "gazed"]),
            );
            section(
                &mut out,
                "gazed log",
                &run(
                    "tail",
                    &["-n", JOURNAL_LINES, gaze_core::init::DINIT_LOG_PATH],
                ),
            );
        }
    }
    section(
        &mut out,
        CONFIG_PATH,
        &fs::read_to_string(CONFIG_PATH).unwrap_or_else(|e| format!("unreadable: {e}")),
    );

    let names = Names::new(
        &[username, &crate::get_current_user()],
        &hostnames(),
        &os_release,
    );
    let text = names.redact_report(&out);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let name = format!("gaze-report-{stamp}.txt");
    match create_private(Path::new(&name), &text) {
        Ok(()) => Ok(PathBuf::from(name)),
        Err(_) => {
            let fallback = std::env::temp_dir().join(&name);
            create_private(&fallback, &text)?;
            Ok(fallback)
        }
    }
}

fn create_private(path: &Path, text: &str) -> std::io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())?;
    if super::desktop::under_sudo()
        && let Ok(Some(user)) =
            nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(super::desktop::owning_uid()))
    {
        let _ = std::os::unix::fs::fchown(&file, Some(user.uid.as_raw()), Some(user.gid.as_raw()));
    }
    Ok(())
}

type Section = (&'static str, String);

fn section(out: &mut Vec<Section>, title: &'static str, body: &str) {
    out.push((
        title,
        console::strip_ansi_codes(body.trim_end()).into_owned(),
    ));
}

fn run(program: &str, args: &[&str]) -> String {
    match command_output(program, args) {
        Ok((_, text)) if !text.is_empty() => text,
        Ok(_) => "(no output)".to_string(),
        Err(e) => format!("{program} unavailable: {e}"),
    }
}

fn desktop_session() -> String {
    [
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "XDG_SESSION_TYPE",
        "DESKTOP_SESSION",
    ]
    .iter()
    .map(|key| format!("{key}={}", std::env::var(key).unwrap_or_default()))
    .collect::<Vec<_>>()
    .join("\n")
}

fn installed_packages() -> String {
    let queries: [(&str, &[&str]); 3] = [
        ("dpkg-query", &["-W", "-f=${Package} ${Version}\n", "gaze*"]),
        ("rpm", &["-qa", "gaze*"]),
        ("pacman", &["-Qs", "^gaze"]),
    ];
    let found: Vec<String> = queries
        .iter()
        .filter_map(|(program, args)| match command_output(program, args) {
            Ok((true, text)) if !text.is_empty() => Some(text),
            _ => None,
        })
        .collect();
    if found.is_empty() {
        "no Gaze packages found through dpkg, rpm or pacman".to_string()
    } else {
        found.join("\n")
    }
}

fn pam_lines() -> String {
    let mut lines = Vec::new();
    for dir in ["/etc/pam.d", VENDOR_PAM_DIR] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
            let Ok(contents) = fs::read_to_string(&path) else {
                continue;
            };
            for line in contents.lines() {
                let trimmed = line.trim();
                if !trimmed.starts_with('#') && trimmed.contains("gaze") {
                    lines.push(format!("{}: {trimmed}", path.display()));
                }
            }
        }
    }
    if lines.is_empty() {
        "no PAM service references Gaze".to_string()
    } else {
        lines.join("\n")
    }
}

fn hostnames() -> Vec<String> {
    [
        fs::read_to_string("/etc/hostname").ok(),
        command_output("uname", &["-n"]).ok().map(|(_, name)| name),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NameKind {
    User,
    Host,
}

impl NameKind {
    fn placeholder(self) -> &'static str {
        match self {
            Self::User => "<user>",
            Self::Host => "<host>",
        }
    }
}

struct Name {
    text: String,
    kind: NameKind,
    ambiguous: bool,
}

struct Names(Vec<Name>);

impl Names {
    fn new(usernames: &[&str], hostnames: &[String], os_release: &str) -> Self {
        let distro_ids = distro_ids(os_release);
        let users = usernames
            .iter()
            .map(|name| (name.trim(), NameKind::User))
            .filter(|(name, _)| *name != "root");
        let hosts = hostnames
            .iter()
            .map(|name| name.trim())
            .flat_map(|name| [name, name.split('.').next().unwrap_or_default()])
            .map(|name| (name, NameKind::Host))
            .filter(|(name, _)| *name != "localhost");
        let mut names: Vec<Name> = users
            .chain(hosts)
            .filter(|(text, _)| !text.is_empty())
            .map(|(text, kind)| Name {
                text: text.to_string(),
                kind,
                ambiguous: text.chars().count() == 1
                    || COMMON_WORDS.contains(&text)
                    || distro_ids.iter().any(|id| id == text),
            })
            .collect();
        names.sort_by_key(|name| std::cmp::Reverse(name.text.len()));
        Self(names)
    }

    fn redact_report(&self, sections: &[Section]) -> String {
        sections
            .iter()
            .map(|(title, body)| {
                let body = if *title == OS_RELEASE_PATH {
                    body.clone()
                } else {
                    self.redact(body)
                };
                format!("===== {title} =====\n{body}\n\n")
            })
            .collect()
    }

    fn redact(&self, text: &str) -> String {
        text.split_inclusive('\n')
            .map(|line| match journal_host(line) {
                Some(host) => format!(
                    "{}<host>{}",
                    &line[..host.start],
                    self.redact_names(&line[host.end..])
                ),
                None => self.redact_names(line),
            })
            .collect()
    }

    fn redact_names(&self, line: &str) -> String {
        let mut out = String::new();
        let mut at = 0;
        while let Some(next) = line[at..].chars().next() {
            let (before, rest) = line.split_at(at);
            let found = home_owner(before, rest)
                .map(|len| (len, NameKind::User))
                .or_else(|| {
                    self.0
                        .iter()
                        .find(|name| name.occurs(before, rest))
                        .map(|name| (name.text.len(), name.kind))
                });
            if let Some((len, kind)) = found {
                out.push_str(kind.placeholder());
                at += len;
            } else {
                out.push(next);
                at += next.len_utf8();
            }
        }
        out
    }
}

impl Name {
    fn occurs(&self, before: &str, rest: &str) -> bool {
        let Some(after) = rest.strip_prefix(self.text.as_str()) else {
            return false;
        };
        !before.ends_with(is_word_char)
            && !after.starts_with(is_word_char)
            && (!self.ambiguous || self.is_used_as_a_name(before, after))
    }

    fn is_used_as_a_name(&self, before: &str, after: &str) -> bool {
        let cue = before
            .trim_end_matches([' ', '=', ':', '"', '\'', '`', '/', '('])
            .rsplit(|c: char| !is_word_char(c) && c != '-')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let separated = !before.ends_with(|c: char| is_word_char(c) || c == '-');
        match self.kind {
            NameKind::User => {
                separated
                    && (USER_CUES.contains(&cue.as_str())
                        || cue == "--user"
                        || after.starts_with('@')
                        || after.starts_with("'s ")
                        || after.starts_with(" has "))
            }
            NameKind::Host => {
                before.ends_with('@') || separated && HOST_CUES.contains(&cue.as_str())
            }
        }
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn distro_ids(os_release: &str) -> Vec<String> {
    os_release
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| matches!(key.trim(), "ID" | "ID_LIKE"))
        .flat_map(|(_, value)| value.trim().trim_matches(['"', '\'']).split_whitespace())
        .map(str::to_string)
        .collect()
}

/// The journal keeps the name the machine had when it logged a line, which may be an old one.
fn journal_host(line: &str) -> Option<std::ops::Range<usize>> {
    let (stamp, rest) = line.split_once(' ')?;
    let bytes = stamp.as_bytes();
    let dated = bytes.len() >= 19
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && (bytes[4], bytes[7], bytes[10], bytes[13]) == (b'-', b'-', b'T', b':')
        && !stamp.ends_with('Z');
    let (host, message) = rest.split_once(' ')?;
    let (source, _) = message.split_once(':')?;
    (dated && !host.is_empty() && !source.contains(' '))
        .then(|| stamp.len() + 1..stamp.len() + 1 + host.len())
}

fn home_owner(before: &str, rest: &str) -> Option<usize> {
    if !before.ends_with("/home/") {
        return None;
    }
    let len = rest
        .find(|c: char| c.is_whitespace() || "/\"'`:;,()<>".contains(c))
        .unwrap_or(rest.len());
    (len > 0).then_some(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARCH: &str = "NAME=\"Arch Linux\"\nID=arch\nHOME_URL=\"https://archlinux.org/\"\n";

    fn redact(text: &str, users: &[&str], host: &str) -> String {
        Names::new(users, &[host.to_string()], ARCH).redact(text)
    }

    #[test]
    fn the_report_hides_the_user_and_host_but_keeps_root() {
        assert_eq!(
            redact(
                "alice@laptop-7: /home/alice/.config ok; root stays",
                &["alice", "root"],
                "laptop-7"
            ),
            "<user>@<host>: /home/<user>/.config ok; root stays"
        );
        assert_eq!(
            redact(
                "bob ran it for bobby on bobs-pc",
                &["bobby", "bob"],
                "bobs-pc"
            ),
            "<user> ran it for <user> on <host>"
        );
        assert_eq!(redact("nothing here", &["", " "], "\n"), "nothing here");
        assert_eq!(redact("a <user> tag", &["user"], ""), "a <<user>> tag");
    }

    #[test]
    fn names_inside_longer_words_are_left_alone() {
        assert_eq!(
            redact("scanning for ann, annotated: ann.", &["ann"], ""),
            "scanning for <user>, annotated: <user>."
        );
        assert_eq!(
            redact("max_seconds = 3 # max", &["max"], ""),
            "max_seconds = 3 # <user>"
        );
        assert_eq!(redact("Žann ann", &["ann"], ""), "Žann <user>");
    }

    #[test]
    fn a_host_named_after_the_distribution_keeps_its_identifiers() {
        let sections = [
            (OS_RELEASE_PATH, ARCH.to_string()),
            (
                "gazed journal",
                "2026-12-22T10:00:00-05:00 arch gazed[7]: see https://wiki.archlinux.org on arch"
                    .to_string(),
            ),
            ("kernel", "Linux 6.18.1-arch1-1 x86_64".to_string()),
            ("prompt", "ann@arch hostname=arch".to_string()),
        ];
        let text = Names::new(&["ann"], &["arch\n".to_string()], ARCH).redact_report(&sections);
        assert!(text.contains(ARCH.trim_end()), "{text}");
        assert!(text.contains("-05:00 <host> gazed[7]: see https://wiki.archlinux.org on arch"));
        assert!(text.contains("6.18.1-arch1-1"), "{text}");
        assert!(text.contains("<user>@<host> hostname=<host>"), "{text}");
    }

    #[test]
    fn os_release_is_copied_unchanged_whatever_the_names_are() {
        let sections = [(OS_RELEASE_PATH, ARCH.to_string())];
        let names = Names::new(&["archlinux"], &["Linux".to_string()], ARCH);
        assert_eq!(
            names.redact_report(&sections),
            format!("===== /etc/os-release =====\n{ARCH}\n\n")
        );
    }

    #[test]
    fn short_usernames_are_hidden() {
        for name in ["al", "x", "is"] {
            for (text, expected) in [
                (
                    "no faces are enrolled for {}",
                    "no faces are enrolled for <user>",
                ),
                (
                    "Run `gaze add-face --user {} default`.",
                    "Run `gaze add-face --user <user> default`.",
                ),
                ("sudo authenticates {}, so", "sudo authenticates <user>, so"),
                ("never reaches {}'s face", "never reaches <user>'s face"),
                (
                    "{} has no enrolled KWallet",
                    "<user> has no enrolled KWallet",
                ),
                ("but {} has no enrolled", "but <user> has no enrolled"),
                ("User '{}' not found", "User '<user>' not found"),
                ("user={} ok", "user=<user> ok"),
                ("/var/home/{}/x.log", "/var/home/<user>/x.log"),
                (
                    "/var/lib/gaze/users/{}/face",
                    "/var/lib/gaze/users/<user>/face",
                ),
                ("{}@box", "<user>@box"),
            ] {
                assert_eq!(redact(&text.replace("{}", name), &[name], ""), expected);
            }
        }
        assert_eq!(redact("[al] ok", &["al"], ""), "[<user>] ok");
    }

    #[test]
    fn names_that_are_common_words_do_not_mangle_the_text() {
        assert_eq!(
            redact("a TPM-protected key is x86_64", &["a", "is", "x"], ""),
            "a TPM-protected key is x86_64"
        );
        assert_eq!(
            redact(
                "gaze doctor: /etc/gaze/config.toml for gaze",
                &["gaze"],
                "gaze"
            ),
            "gaze doctor: /etc/gaze/config.toml for <user>"
        );
    }

    #[test]
    fn every_home_directory_is_hidden() {
        assert_eq!(
            redact("/home/ann.smith/.cache, '/home/bob' /home/", &["ann"], ""),
            "/home/<user>/.cache, '/home/<user>' /home/"
        );
    }

    #[test]
    fn the_journal_host_is_hidden_even_after_a_rename() {
        assert_eq!(
            redact(
                "2026-11-25T11:21:55-05:00 hermes systemd[1]: Stopped Gaze.\n-- Boot 1 --\n",
                &[],
                "newname"
            ),
            "2026-11-25T11:21:55-05:00 <host> systemd[1]: Stopped Gaze.\n-- Boot 1 --\n"
        );
        let daemon_line = "2026-11-10T05:02:26.462729Z INFO gazed: loaded";
        assert_eq!(redact(daemon_line, &[], ""), daemon_line);
    }

    #[test]
    fn a_domain_name_hides_the_short_host_name_too() {
        assert_eq!(
            redact("box9.example.org and box9", &[], "box9.example.org"),
            "<host> and <host>"
        );
    }

    #[test]
    fn colored_log_lines_are_matched_without_their_escapes() {
        let mut sections = Vec::new();
        section(&mut sections, "gazed log", "user=\x1b[1mann\x1b[0m");
        assert_eq!(
            Names::new(&["ann"], &[], "").redact_report(&sections),
            "===== gazed log =====\nuser=<user>\n\n"
        );
    }
}
