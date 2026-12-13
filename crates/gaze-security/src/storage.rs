// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

//! Best-effort offline-attack warning, not an encryption or boot-integrity attestation.
//! Follow the device which actually holds the state directory, not just the root mount.

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskEncryption {
    Encrypted,
    Unencrypted,
    Unknown,
}

pub fn disk_encryption(path: &Path) -> DiskEncryption {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let mut metadata = None;
        for ancestor in path.ancestors() {
            match std::fs::metadata(ancestor) {
                Ok(meta) => {
                    metadata = Some((ancestor, meta));
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return DiskEncryption::Unknown,
            }
        }
        let Some((ancestor, meta)) = metadata else {
            return DiskEncryption::Unknown;
        };
        // btrfs gives every subvolume an anonymous device number (major 0) that has no
        // /sys/dev/block entry; its member devices are listed under /sys/fs/btrfs instead.
        if libc::major(meta.dev()) == 0 {
            let (Ok(path), Ok(mountinfo)) = (
                std::fs::canonicalize(ancestor),
                std::fs::read_to_string("/proc/self/mountinfo"),
            ) else {
                return DiskEncryption::Unknown;
            };
            return btrfs_encryption(&path, &mountinfo, Path::new("/sys/fs/btrfs"));
        }
        let device = Path::new("/sys/dev/block").join(format!(
            "{}:{}",
            libc::major(meta.dev()),
            libc::minor(meta.dev())
        ));
        device_encryption(&device, &mut std::collections::HashSet::new())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        DiskEncryption::Unknown
    }
}

/// A separately mounted template, key, or credential directory must not be hidden
/// by an encrypted root filesystem. Unknown on any path remains unknown overall.
pub fn disk_encryption_for_paths(paths: &[&Path]) -> DiskEncryption {
    if paths.is_empty() {
        return DiskEncryption::Unknown;
    }
    paths.iter().map(|path| disk_encryption(path)).fold(
        DiskEncryption::Encrypted,
        |combined, next| match (combined, next) {
            (DiskEncryption::Unencrypted, _) | (_, DiskEncryption::Unencrypted) => {
                DiskEncryption::Unencrypted
            }
            (DiskEncryption::Unknown, _) | (_, DiskEncryption::Unknown) => DiskEncryption::Unknown,
            _ => DiskEncryption::Encrypted,
        },
    )
}

/// Unknown must produce a warning too: network, overlay, and inaccessible sysfs
/// cannot safely be called either encrypted or unencrypted.
pub fn encryption_warning(status: DiskEncryption) -> Option<&'static str> {
    match status {
        DiskEncryption::Encrypted => None,
        DiskEncryption::Unencrypted => Some(
            "Gaze state storage appears unencrypted. TPM sealing has no PCR policy: someone who boots another OS on this machine can unseal accessible keys and recover face templates and enrolled keyring/wallet passwords. Enable full-disk encryption for the storage holding /var/lib/gaze; TPM encryption alone does not prevent this attack.",
        ),
        DiskEncryption::Unknown => Some(
            "Gaze could not verify encryption of its state storage. TPM sealing has no PCR policy: a live-USB/root attacker on this machine can unseal accessible keys, including enrolled keyring/wallet passwords. Verify that the storage holding /var/lib/gaze is protected by full-disk encryption; do not assume the TPM protects against an alternate boot.",
        ),
    }
}

/// Encryption of the btrfs filesystem mounted at the deepest mount point above `path`:
/// every member device under `sys_fs_btrfs/<fsid>/devices` must be encrypted. Anything other
/// than btrfs, or a filesystem whose members cannot be found, stays unknown.
#[cfg(any(target_os = "linux", test))]
fn btrfs_encryption(path: &Path, mountinfo: &str, sys_fs_btrfs: &Path) -> DiskEncryption {
    let Some((fstype, source)) = mountinfo
        .lines()
        .filter_map(|line| {
            let (mount, filesystem) = line.split_once(" - ")?;
            let mount_point = unescape_mountinfo(mount.split(' ').nth(4)?);
            let mut filesystem = filesystem.split(' ');
            let fstype = filesystem.next()?;
            let source = unescape_mountinfo(filesystem.next()?);
            path.starts_with(&mount_point)
                .then_some((mount_point.len(), fstype, source))
        })
        .max_by_key(|(depth, _, _)| *depth)
        .map(|(_, fstype, source)| (fstype, source))
    else {
        return DiskEncryption::Unknown;
    };
    if fstype != "btrfs" {
        return DiskEncryption::Unknown;
    }
    let Some(name) = std::fs::canonicalize(source)
        .ok()
        .and_then(|device| device.file_name().map(|name| name.to_owned()))
    else {
        return DiskEncryption::Unknown;
    };
    let Ok(filesystems) = std::fs::read_dir(sys_fs_btrfs) else {
        return DiskEncryption::Unknown;
    };
    for filesystem in filesystems.flatten() {
        let devices = filesystem.path().join("devices");
        if !devices.join(&name).exists() {
            continue;
        }
        let Ok(members) = std::fs::read_dir(&devices) else {
            return DiskEncryption::Unknown;
        };
        let mut status = DiskEncryption::Encrypted;
        for member in members {
            let Ok(member) = member else {
                return DiskEncryption::Unknown;
            };
            match device_encryption(&member.path(), &mut Default::default()) {
                DiskEncryption::Unencrypted => return DiskEncryption::Unencrypted,
                DiskEncryption::Unknown => status = DiskEncryption::Unknown,
                DiskEncryption::Encrypted => {}
            }
        }
        return status;
    }
    DiskEncryption::Unknown
}

#[cfg(any(target_os = "linux", test))]
fn unescape_mountinfo(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = bytes
            .get(i + 1..i + 4)
            .filter(|digits| bytes[i] == b'\\' && digits.iter().all(|d| (b'0'..=b'7').contains(d)))
            .and_then(|digits| u8::from_str_radix(std::str::from_utf8(digits).ok()?, 8).ok());
        match escaped {
            Some(byte) => {
                out.push(byte);
                i += 4;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(any(target_os = "linux", test))]
fn device_encryption(
    path: &Path,
    visited: &mut std::collections::HashSet<std::path::PathBuf>,
) -> DiskEncryption {
    let Ok(path) = std::fs::canonicalize(path) else {
        return DiskEncryption::Unknown;
    };
    if !visited.insert(path.clone()) {
        return DiskEncryption::Unknown;
    }
    let result = (|| {
        if path.join("dm").exists() {
            let Ok(uuid) = std::fs::read_to_string(path.join("dm/uuid")) else {
                return DiskEncryption::Unknown;
            };
            // cryptsetup also manages VERITY and INTEGRITY mappings: those do not
            // encrypt anything. Only recognize actual encryption target UUIDs.
            if [
                "CRYPT-LUKS1-",
                "CRYPT-LUKS2-",
                "CRYPT-PLAIN-",
                "CRYPT-TCRYPT-",
                "CRYPT-BITLK-",
                "CRYPT-FVAULT2-",
            ]
            .iter()
            .any(|prefix| uuid.starts_with(prefix))
            {
                return DiskEncryption::Encrypted;
            }
        }
        if path.join("partition").exists() {
            return path.parent().map_or(DiskEncryption::Unknown, |parent| {
                device_encryption(parent, visited)
            });
        }
        let Ok(slaves) = std::fs::read_dir(path.join("slaves")) else {
            return DiskEncryption::Unknown;
        };
        let mut statuses = Vec::new();
        for slave in slaves {
            let Ok(slave) = slave else {
                return DiskEncryption::Unknown;
            };
            statuses.push(device_encryption(&slave.path(), visited));
        }
        if !statuses.is_empty() {
            if statuses.contains(&DiskEncryption::Unencrypted) {
                return DiskEncryption::Unencrypted;
            }
            if statuses.contains(&DiskEncryption::Unknown) {
                return DiskEncryption::Unknown;
            }
            return DiskEncryption::Encrypted;
        }
        if path.join("dm").exists() || path.join("loop").exists() {
            DiskEncryption::Unknown
        } else {
            DiskEncryption::Unencrypted
        }
    })();
    visited.remove(&path);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn every_backing_path_must_be_encrypted() {
        let root = tempfile::tempdir().unwrap();
        let plain = root.path().join("disk");
        let crypt = root.path().join("crypt");
        let lvm = root.path().join("lvm");
        for path in [&plain, &crypt, &lvm] {
            fs::create_dir_all(path.join("slaves")).unwrap();
        }
        fs::create_dir(crypt.join("dm")).unwrap();
        fs::write(crypt.join("dm/uuid"), "CRYPT-LUKS2-test").unwrap();
        fs::create_dir(lvm.join("dm")).unwrap();
        fs::write(lvm.join("dm/uuid"), "LVM-test").unwrap();
        let detect = |path: &Path| device_encryption(path, &mut Default::default());
        assert_eq!(detect(&plain), DiskEncryption::Unencrypted);
        assert_eq!(detect(&crypt), DiskEncryption::Encrypted);
        symlink(&crypt, lvm.join("slaves/crypt")).unwrap();
        assert_eq!(detect(&lvm), DiskEncryption::Encrypted);
        symlink(&plain, lvm.join("slaves/plain")).unwrap();
        assert_eq!(detect(&lvm), DiskEncryption::Unencrypted);
        fs::remove_file(lvm.join("slaves/plain")).unwrap();
        symlink(&lvm, lvm.join("slaves/cycle")).unwrap();
        assert_eq!(detect(&lvm), DiskEncryption::Unknown);
        assert_eq!(
            detect(&root.path().join("missing")),
            DiskEncryption::Unknown
        );
    }

    #[test]
    fn integrity_only_mappings_are_not_reported_as_encrypted() {
        let root = tempfile::tempdir().unwrap();
        let plain = root.path().join("disk");
        let mapping = root.path().join("mapping");
        std::fs::create_dir_all(plain.join("slaves")).unwrap();
        std::fs::create_dir_all(mapping.join("slaves")).unwrap();
        std::fs::create_dir(mapping.join("dm")).unwrap();
        symlink(&plain, mapping.join("slaves/disk")).unwrap();
        for uuid in ["CRYPT-VERITY-test", "CRYPT-INTEGRITY-test"] {
            std::fs::write(mapping.join("dm/uuid"), uuid).unwrap();
            assert_eq!(
                device_encryption(&mapping, &mut Default::default()),
                DiskEncryption::Unencrypted
            );
        }
    }

    /// A btrfs filesystem on `members` (name, encrypted), mounted at `/` from the first member.
    fn btrfs_tree(root: &Path, members: &[(&str, bool)]) -> (String, std::path::PathBuf) {
        let dev = root.join("dev");
        let block = root.join("sys/block");
        let devices = root.join("sys/fs/btrfs/fsid/devices");
        fs::create_dir_all(dev.join("mapper")).unwrap();
        fs::create_dir_all(&devices).unwrap();
        for (name, encrypted) in members {
            fs::write(dev.join(name), "").unwrap();
            let node = block.join(name);
            fs::create_dir_all(node.join("slaves")).unwrap();
            if *encrypted {
                fs::create_dir(node.join("dm")).unwrap();
                fs::write(node.join("dm/uuid"), "CRYPT-LUKS2-test").unwrap();
            }
            symlink(&node, devices.join(name)).unwrap();
        }
        symlink(dev.join(members[0].0), dev.join("mapper/luks-test")).unwrap();
        let mountinfo = format!(
            "22 1 0:39 /root / rw,relatime shared:1 - btrfs {} rw,ssd\n\
             23 22 259:5 / /boot rw,relatime shared:2 - ext4 /dev/nvme0n1p5 rw\n",
            dev.join("mapper/luks-test").display()
        );
        (mountinfo, root.join("sys/fs/btrfs"))
    }

    #[test]
    fn btrfs_on_luks_is_encrypted() {
        let root = tempfile::tempdir().unwrap();
        let (mountinfo, btrfs) = btrfs_tree(root.path(), &[("dm-0", true)]);
        assert_eq!(
            btrfs_encryption(Path::new("/var/lib/gaze"), &mountinfo, &btrfs),
            DiskEncryption::Encrypted
        );
    }

    #[test]
    fn every_btrfs_member_must_be_encrypted() {
        let root = tempfile::tempdir().unwrap();
        let (mountinfo, btrfs) = btrfs_tree(root.path(), &[("dm-0", true), ("nvme1n1", false)]);
        assert_eq!(
            btrfs_encryption(Path::new("/var/lib/gaze"), &mountinfo, &btrfs),
            DiskEncryption::Unencrypted
        );
    }

    #[test]
    fn the_deepest_mount_decides_and_other_filesystems_stay_unknown() {
        let root = tempfile::tempdir().unwrap();
        let (mountinfo, btrfs) = btrfs_tree(root.path(), &[("dm-0", true)]);
        assert_eq!(
            btrfs_encryption(Path::new("/boot/efi"), &mountinfo, &btrfs),
            DiskEncryption::Unknown
        );
        let overlay = "30 1 0:50 / /var/lib rw - overlay overlay rw\n";
        assert_eq!(
            btrfs_encryption(
                Path::new("/var/lib/gaze"),
                &format!("{mountinfo}{overlay}"),
                &btrfs
            ),
            DiskEncryption::Unknown
        );
        assert_eq!(
            btrfs_encryption(
                Path::new("/var/lib/gaze"),
                &mountinfo,
                &root.path().join("none")
            ),
            DiskEncryption::Unknown
        );
    }

    #[test]
    fn escaped_mount_points_still_decide() {
        let root = tempfile::tempdir().unwrap();
        let (mountinfo, btrfs) = btrfs_tree(root.path(), &[("dm-0", true)]);
        let spaced = "31 1 0:51 / /mnt/my\\040disk rw - overlay overlay rw\n";
        assert_eq!(
            btrfs_encryption(
                Path::new("/mnt/my disk/gaze"),
                &format!("{mountinfo}{spaced}"),
                &btrfs
            ),
            DiskEncryption::Unknown
        );
        assert_eq!(unescape_mountinfo("/a\\011b\\134c\\0"), "/a\tb\\c\\0");
        assert_eq!(unescape_mountinfo("/a\\777"), "/a\\777");
    }

    #[test]
    fn unknown_storage_is_not_a_security_checkmark() {
        assert!(encryption_warning(DiskEncryption::Encrypted).is_none());
        for state in [DiskEncryption::Unencrypted, DiskEncryption::Unknown] {
            let warning = encryption_warning(state).unwrap();
            assert!(warning.contains("no PCR policy"));
            assert!(warning.contains("passwords"));
        }
    }
}
