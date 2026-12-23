// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::*;

const OWNERS_FILE: &str = ".gaze-owners";
const PASSWD: &str = "/etc/passwd";
const PASSWD_BACKUP: &str = "/etc/passwd-";

#[derive(Debug, PartialEq, Eq)]
pub enum OwnerCheck {
    Current,
    Reassigned { previous_uid: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Owner {
    uid: u32,
    /// Set only for accounts in /etc/passwd. Directory accounts can drop out of NSS while offline.
    local_since: Option<Duration>,
}

#[derive(Debug)]
struct Snapshot {
    as_of: Duration,
    accounts: HashMap<String, Option<u32>>,
}

/// The local account list now and just before its last change. The older one still shows a
/// deletion after the same name has been added back.
#[derive(Debug, Default)]
pub struct LocalAccounts {
    current: Option<Snapshot>,
    previous: Option<Snapshot>,
}

fn since_epoch(time: SystemTime) -> Duration {
    time.duration_since(UNIX_EPOCH).unwrap_or_default()
}

impl Snapshot {
    fn read(path: &Path) -> std::io::Result<(Self, Duration)> {
        let started = since_epoch(SystemTime::now());
        let mut file = File::open(path)?;
        let mut contents = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut contents)?;
        let modified = since_epoch(file.metadata()?.modified()?);
        let contents = String::from_utf8_lossy(&contents);
        let accounts: HashMap<String, Option<u32>> = contents
            .lines()
            .filter_map(|line| line.split_once(':'))
            .map(|(name, rest)| {
                let uid = rest.split(':').nth(1).and_then(|uid| uid.parse().ok());
                (name.to_string(), uid)
            })
            .collect();
        // A list caught mid-write must not read as every other account being deleted.
        if !contents.ends_with('\n') || !accounts.contains_key("root") {
            return Err(std::io::Error::other(format!(
                "{} is incomplete",
                path.display()
            )));
        }
        let snapshot = Self {
            // A clock that boots behind must not make the backup look newer than this list.
            as_of: started.max(modified),
            accounts,
        };
        Ok((snapshot, modified))
    }
}

impl LocalAccounts {
    pub fn read() -> Self {
        Self::read_from(Path::new(PASSWD), Path::new(PASSWD_BACKUP))
    }

    pub(crate) fn read_from(passwd: &Path, backup: &Path) -> Self {
        let (current, modified) = match Snapshot::read(passwd) {
            Ok(read) => read,
            Err(error) => {
                warn!(%error, "could not read the local account list");
                return Self::default();
            }
        };
        // The backup keeps the replaced file's time, so a newer one is still being written.
        let previous = Snapshot::read(backup)
            .ok()
            .filter(|(_, written)| *written <= modified)
            .map(|(snapshot, written)| Snapshot {
                as_of: written,
                ..snapshot
            });
        Self {
            current: Some(current),
            previous,
        }
    }

    pub fn local_uid(&self, username: &str) -> Option<u32> {
        *self.current.as_ref()?.accounts.get(username)?
    }

    fn local_since(&self, username: &str) -> Option<Duration> {
        self.current
            .as_ref()
            .filter(|current| current.accounts.contains_key(username))
            .map(|current| current.as_of)
    }

    fn deleted(&self, username: &str, owner: &Owner) -> bool {
        let lacks = |snapshot: &Snapshot| !snapshot.accounts.contains_key(username);
        // The current list is read after the record was written, even if the clock says otherwise.
        owner.local_since.is_some_and(|since| {
            self.current.as_ref().is_some_and(lacks)
                || self
                    .previous
                    .as_ref()
                    .is_some_and(|previous| previous.as_of > since && lacks(previous))
        })
    }
}

impl Owner {
    fn parse(line: &str) -> Option<(String, Self)> {
        let mut fields = line.split('\t');
        let uid = fields.next()?.parse().ok()?;
        let username = fields.next()?.to_string();
        let local_since = match fields.next() {
            Some(nanos) => Some(Duration::from_nanos(nanos.parse().ok()?)),
            None => None,
        };
        fields
            .next()
            .is_none()
            .then_some((username, Self { uid, local_since }))
    }

    fn line(&self, username: &str) -> String {
        match self.local_since {
            Some(since) => format!("{}\t{username}\t{}\n", self.uid, since.as_nanos()),
            None => format!("{}\t{username}\n", self.uid),
        }
    }
}

impl UserDatabase {
    fn owners_path(&self) -> std::io::Result<PathBuf> {
        self.base_dir
            .parent()
            .map(|parent| parent.join(OWNERS_FILE))
            .ok_or_else(|| std::io::Error::other("store has no parent"))
    }

    fn read_owners(&self) -> std::io::Result<HashMap<String, Owner>> {
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.owners_path()?)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(HashMap::new());
            }
            Err(error) => return Err(error),
        };
        let mut contents = String::new();
        std::io::Read::read_to_string(&mut file, &mut contents)?;
        contents
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| {
                Owner::parse(line)
                    .ok_or_else(|| std::io::Error::other(format!("malformed {OWNERS_FILE} entry")))
            })
            .collect()
    }

    fn write_owners(&self, owners: &HashMap<String, Owner>) -> std::io::Result<()> {
        let path = self.owners_path()?;
        let parent = path
            .parent()
            .ok_or_else(|| std::io::Error::other("store has no parent"))?;
        let mut entries: Vec<_> = owners.iter().collect();
        entries.sort();
        let contents: String = entries
            .into_iter()
            .map(|(username, owner)| owner.line(username))
            .collect();
        let mut file = private_temp_file(parent, OWNERS_FILE)?;
        file.write_all(contents.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(&path).map_err(|error| error.error)?;
        sync_dir(parent)
    }

    fn retire_user(&mut self, username: &str) -> std::io::Result<()> {
        let user_dir = self.user_dir(username);
        self.users.remove(username);
        if fs::symlink_metadata(&user_dir).is_ok() {
            Self::retire_dir(&user_dir)?;
        }
        Ok(())
    }

    pub fn reconcile_owner(
        &mut self,
        username: &str,
        uid: u32,
        accounts: &LocalAccounts,
    ) -> Result<OwnerCheck, UserDbError> {
        self.ensure_available()?;
        Self::validate_username(username)?;
        let mut owners = self.read_owners()?;
        let current = Owner {
            uid,
            local_since: accounts.local_since(username),
        };
        let recorded = owners.get(username).copied();
        if let Some(recorded) = recorded {
            if recorded.uid != uid || accounts.deleted(username, &recorded) {
                self.retire_user(username)?;
                owners.insert(username.to_string(), current);
                self.write_owners(&owners)?;
                return Ok(OwnerCheck::Reassigned {
                    previous_uid: recorded.uid,
                });
            }
            // A time from a clock that ran ahead would hide later deletions, so replace it.
            let ahead = current.local_since < recorded.local_since;
            if current.local_since.is_none() || (recorded.local_since.is_some() && !ahead) {
                return Ok(OwnerCheck::Current);
            }
        }
        if recorded.is_some() || fs::symlink_metadata(self.user_dir(username)).is_ok() {
            owners.insert(username.to_string(), current);
            self.write_owners(&owners)?;
        }
        Ok(OwnerCheck::Current)
    }

    pub fn enrolled_users(&self) -> Vec<String> {
        self.users.keys().cloned().collect()
    }

    pub fn deleted_accounts(&self, accounts: &LocalAccounts) -> Result<Vec<String>, UserDbError> {
        let owners = self.read_owners()?;
        Ok(owners
            .into_iter()
            .filter(|(username, owner)| accounts.deleted(username, owner))
            .map(|(username, _)| username)
            .collect())
    }

    pub fn forget_account(&mut self, username: &str) -> Result<(), UserDbError> {
        self.ensure_available()?;
        Self::validate_username(username)?;
        self.retire_user(username)?;
        let mut owners = self.read_owners()?;
        owners.remove(username);
        self.write_owners(&owners)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::users::tests::{TempDir, embedding, rgb_embeds};

    fn store(temp: &TempDir) -> UserDatabase {
        let base = temp.path().join("users");
        UserDatabase::new(base.to_str().unwrap(), 4).unwrap()
    }

    fn enroll(db: &mut UserDatabase, username: &str) {
        db.add_template(
            username,
            "face",
            "template",
            rgb_embeds(vec![embedding(&[1.0, 0.0])]),
        )
        .unwrap();
    }

    fn snapshot(as_of: u64, names: &[&str]) -> Option<Snapshot> {
        Some(Snapshot {
            as_of: Duration::from_secs(as_of),
            accounts: names
                .iter()
                .map(|name| (name.to_string(), Some(1500)))
                .collect(),
        })
    }

    fn accounts(as_of: u64, names: &[&str]) -> LocalAccounts {
        LocalAccounts {
            current: snapshot(as_of, names),
            previous: None,
        }
    }

    fn directory() -> LocalAccounts {
        accounts(1, &["root"])
    }

    #[test]
    fn the_enrolling_account_keeps_its_templates() {
        let temp = tempfile::tempdir().unwrap();
        let mut db = store(&temp);
        enroll(&mut db, "bob");
        for as_of in [10, 20] {
            assert_eq!(
                db.reconcile_owner("bob", 1500, &accounts(as_of, &["root", "bob"]))
                    .unwrap(),
                OwnerCheck::Current
            );
        }
        assert_eq!(db.list_faces("bob").unwrap().len(), 1);
    }

    #[test]
    fn a_recreated_account_does_not_inherit_templates() {
        let temp = tempfile::tempdir().unwrap();
        let mut db = store(&temp);
        enroll(&mut db, "bob");
        db.reconcile_owner("bob", 1500, &directory()).unwrap();

        assert_eq!(
            db.reconcile_owner("bob", 1600, &directory()).unwrap(),
            OwnerCheck::Reassigned { previous_uid: 1500 }
        );
        assert!(db.list_faces("bob").is_err());
        assert!(!temp.path().join("users/bob").exists());

        let mut reopened = store(&temp);
        assert!(reopened.list_faces("bob").is_err());
        assert_eq!(
            reopened.reconcile_owner("bob", 1600, &directory()).unwrap(),
            OwnerCheck::Current
        );
    }

    #[test]
    fn an_account_recreated_with_the_same_uid_does_not_inherit_templates() {
        let temp = tempfile::tempdir().unwrap();
        let mut db = store(&temp);
        enroll(&mut db, "bob");
        db.reconcile_owner("bob", 1500, &accounts(10, &["root", "bob"]))
            .unwrap();

        let recreated = LocalAccounts {
            current: snapshot(30, &["root", "bob"]),
            previous: snapshot(20, &["root"]),
        };
        assert_eq!(
            db.reconcile_owner("bob", 1500, &recreated).unwrap(),
            OwnerCheck::Reassigned { previous_uid: 1500 }
        );
        assert!(db.list_faces("bob").is_err());

        enroll(&mut db, "bob");
        assert_eq!(
            db.reconcile_owner("bob", 1500, &recreated).unwrap(),
            OwnerCheck::Current
        );
        assert_eq!(db.list_faces("bob").unwrap().len(), 1);
    }

    #[test]
    fn an_account_list_from_before_enrollment_is_not_a_deletion() {
        let temp = tempfile::tempdir().unwrap();
        let mut db = store(&temp);
        enroll(&mut db, "bob");
        let after_useradd = |as_of| LocalAccounts {
            current: snapshot(as_of, &["root", "bob"]),
            previous: snapshot(5, &["root"]),
        };
        for as_of in [10, 20] {
            assert_eq!(
                db.reconcile_owner("bob", 1500, &after_useradd(as_of))
                    .unwrap(),
                OwnerCheck::Current
            );
        }
        assert!(db.deleted_accounts(&after_useradd(30)).unwrap().is_empty());
    }

    #[test]
    fn deleted_local_accounts_are_forgotten() {
        let temp = tempfile::tempdir().unwrap();
        let mut db = store(&temp);
        enroll(&mut db, "bob");
        enroll(&mut db, "ldap");
        db.reconcile_owner("bob", 1500, &accounts(10, &["root", "bob"]))
            .unwrap();
        db.reconcile_owner("ldap", 9000, &accounts(10, &["root", "bob"]))
            .unwrap();

        let gone = accounts(20, &["root"]);
        assert_eq!(db.deleted_accounts(&gone).unwrap(), ["bob"]);
        db.forget_account("bob").unwrap();
        assert!(db.deleted_accounts(&gone).unwrap().is_empty());
        assert!(!temp.path().join("users/bob").exists());
        assert_eq!(db.enrolled_users(), ["ldap"]);
    }

    #[test]
    fn records_without_a_time_are_kept_and_completed() {
        let temp = tempfile::tempdir().unwrap();
        let mut db = store(&temp);
        enroll(&mut db, "bob");
        fs::write(temp.path().join(OWNERS_FILE), "1500\tbob\n").unwrap();
        assert!(
            db.deleted_accounts(&accounts(10, &["root"]))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            db.reconcile_owner("bob", 1500, &accounts(10, &["root", "bob"]))
                .unwrap(),
            OwnerCheck::Current
        );
        assert_eq!(db.list_faces("bob").unwrap().len(), 1);
        assert_eq!(
            db.deleted_accounts(&accounts(20, &["root"])).unwrap(),
            ["bob"]
        );
    }

    #[test]
    fn partial_or_unfinished_account_lists_are_ignored() {
        let temp = tempfile::tempdir().unwrap();
        let passwd = temp.path().join("passwd");
        let backup = temp.path().join("passwd-");
        let line = "root:x:0:0::/root:/bin/sh\n";
        let bob = "bob:x:1500:1500::/home/bob:/bin/sh\n";
        let set_time = |path: &Path, secs| {
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
                .unwrap()
        };
        fs::write(&passwd, format!("{line}{bob}")).unwrap();
        fs::write(&backup, line).unwrap();
        set_time(&passwd, 100);
        set_time(&backup, 90);
        let read = LocalAccounts::read_from(&passwd, &backup);
        assert!(read.local_since("bob").is_some());
        assert_eq!(read.local_uid("bob"), Some(1500));
        assert_eq!(read.local_uid("eve"), None);
        assert_eq!(read.previous.unwrap().as_of, Duration::from_secs(90));

        set_time(&backup, 110);
        let read = LocalAccounts::read_from(&passwd, &backup);
        assert!(read.previous.is_none());

        let hour_ahead = SystemTime::now() + Duration::from_secs(3600);
        for (path, time) in [(&passwd, hour_ahead), (&backup, hour_ahead)] {
            let file = File::options().write(true).open(path).unwrap();
            file.set_modified(time).unwrap();
        }
        let read = LocalAccounts::read_from(&passwd, &backup);
        assert!(read.local_since("bob") >= Some(read.previous.unwrap().as_of));

        for partial in [
            "",
            "bob:x:1500:1500::/home/bob:/bin/sh\n",
            "root:x:0:0::/ro",
        ] {
            fs::write(&passwd, partial).unwrap();
            let read = LocalAccounts::read_from(&passwd, &backup);
            assert!(read.current.is_none() && read.previous.is_none());
        }
    }

    #[test]
    fn a_clock_that_ran_ahead_does_not_hide_a_deletion() {
        let temp = tempfile::tempdir().unwrap();
        let mut db = store(&temp);
        let both = ["root", "bob"];
        enroll(&mut db, "bob");
        db.reconcile_owner("bob", 1500, &accounts(9000, &both))
            .unwrap();
        assert_eq!(
            db.deleted_accounts(&accounts(100, &["root"])).unwrap(),
            ["bob"]
        );

        db.reconcile_owner("bob", 1500, &accounts(100, &both))
            .unwrap();
        assert_eq!(db.list_faces("bob").unwrap().len(), 1);
        let recreated = LocalAccounts {
            current: snapshot(300, &both),
            previous: snapshot(200, &["root"]),
        };
        assert_eq!(db.deleted_accounts(&recreated).unwrap(), ["bob"]);
    }

    #[test]
    fn users_without_templates_are_not_recorded() {
        let temp = tempfile::tempdir().unwrap();
        let mut db = store(&temp);
        assert_eq!(
            db.reconcile_owner("eve", 1700, &directory()).unwrap(),
            OwnerCheck::Current
        );
        assert!(!temp.path().join(OWNERS_FILE).exists());
        enroll(&mut db, "eve");
        assert_eq!(
            db.reconcile_owner("eve", 1700, &directory()).unwrap(),
            OwnerCheck::Current
        );
        assert_eq!(db.read_owners().unwrap()["eve"].uid, 1700);
    }

    #[test]
    fn owner_records_survive_names_with_spaces_and_reject_corruption() {
        let temp = tempfile::tempdir().unwrap();
        let mut db = store(&temp);
        enroll(&mut db, "Alice Smith");
        db.reconcile_owner("Alice Smith", 1800, &directory())
            .unwrap();
        assert_eq!(db.read_owners().unwrap()["Alice Smith"].uid, 1800);

        fs::write(temp.path().join(OWNERS_FILE), "not-a-uid\talice\n").unwrap();
        assert!(
            db.reconcile_owner("Alice Smith", 1800, &directory())
                .is_err()
        );
    }
}
