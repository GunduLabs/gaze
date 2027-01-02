// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{Context as _, anyhow};
use gaze_security::tpm::{
    SealedKey, TPM_DEVICES, TPM_RAW_DEVICE, TPM_RM_DEVICE, seal_in, unseal_in,
};
use tss_esapi::constants::response_code::Tss2ResponseCode;
use tss_esapi::structures::{Private, Public};
use tss_esapi::tcti_ldr::DeviceConfig;
use tss_esapi::traits::{Marshall, UnMarshall};
use tss_esapi::{Context, TctiNameConf};
use zeroize::Zeroizing;

use crate::crypto::KEY_LEN;

pub const STATE_DIR: &str = "/var/lib/gaze/tpm";

mod store;
#[cfg(test)]
use store::{BUNDLE_FILE, PRIV_FILE, PUB_FILE, write_private_file};
use store::{ensure_private_dir, persist_bundle, read_sealed_blobs};

/// Marks an error that stays until someone repairs the key files or the TPM.
#[derive(Debug)]
pub struct KeyUnusable;

impl std::fmt::Display for KeyUnusable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("retrying cannot make the key usable")
    }
}

fn mark_if_permanent(error: anyhow::Error) -> anyhow::Error {
    // Format-zero codes cover the TPM being busy, starting up, locked out, or unreachable.
    // Format-one codes reject the request itself, such as a key sealed before a TPM clear.
    let transient = error.is::<std::io::Error>()
        || matches!(
            error.downcast_ref(),
            Some(tss_esapi::Error::Tss2Error(Tss2ResponseCode::FormatZero(_)))
        );
    if transient {
        error
    } else {
        error.context(KeyUnusable)
    }
}

fn unseal_stored(
    context: &mut Context,
    public_bytes: &[u8],
    private_bytes: &[u8],
) -> anyhow::Result<SealedKey> {
    let public =
        Public::unmarshall(public_bytes).context("failed to parse sealed TPM public blob")?;
    let private = Private::try_from(private_bytes.to_vec())
        .map_err(|e| anyhow!("failed to parse sealed TPM private blob: {e}"))?;
    unseal_in(context, public, private).context(
        "could not unseal the template key; if the TPM was cleared, delete the TPM state \
         directory and the template store, then re-enroll",
    )
}

fn missing_key_error(state_dir: &Path) -> anyhow::Error {
    anyhow!(
        "the sealed template key is missing from {} but encrypted templates exist; refusing to \
         generate a replacement key that could not read them. Restore the key from a backup, or \
         remove the template store as well and re-enroll",
        state_dir.display()
    )
    .context(KeyUnusable)
}

/// The DEK stays inside a `Zeroizing` wrapper. Callers borrow it to set up the
/// cipher, and the wrapper wipes it on drop so it does not remain in freed memory.
pub fn load_or_create_dek(
    state_dir: &Path,
    encrypted_templates_exist: bool,
) -> anyhow::Result<SealedKey> {
    if present_devices().is_empty() && !tcti_override_present() {
        return Err(anyhow!(
            "no TPM device found (looked for {TPM_RM_DEVICE} and {TPM_RAW_DEVICE})"
        ));
    }

    ensure_private_dir(state_dir).with_context(|| {
        format!(
            "failed to prepare TPM state directory {}",
            state_dir.display()
        )
    })?;

    let stored = read_sealed_blobs(state_dir).map_err(mark_if_permanent)?;
    let mut context = build_context().context("failed to initialise TPM ESAPI context")?;

    if let Some((public_bytes, private_bytes)) = stored {
        let dek = unseal_stored(&mut context, &public_bytes, &private_bytes)
            .map_err(mark_if_permanent)?;
        // Upgrade only after unsealing has verified that the legacy pair is usable.
        persist_bundle(state_dir, &public_bytes, &private_bytes)?;
        return Ok(dek);
    }

    if encrypted_templates_exist {
        return Err(missing_key_error(state_dir));
    }

    let mut dek = Zeroizing::new([0u8; KEY_LEN]);
    getrandom::fill(&mut *dek)
        .map_err(|e| anyhow!("failed to draw a random data-encryption key: {e}"))?;

    let (public, private) = seal_in(&mut context, &dek)
        .context("failed to seal the template key")
        .map_err(mark_if_permanent)?;
    persist_bundle(state_dir, &public.marshall()?, private.value())?;
    Ok(dek)
}

pub fn available() -> bool {
    !present_devices().is_empty() || tcti_override_present()
}

fn present_devices() -> Vec<&'static str> {
    TPM_DEVICES
        .into_iter()
        .filter(|device| Path::new(device).exists())
        .collect()
}

fn device_is_writable(device: &str) -> Result<(), std::io::Error> {
    let path = std::ffi::CString::new(device)
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    if unsafe { libc::access(path.as_ptr(), libc::R_OK | libc::W_OK) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn tcti_override_present() -> bool {
    ["TPM2TOOLS_TCTI", "TCTI", "TEST_TCTI"]
        .iter()
        .any(|name| std::env::var_os(name).is_some())
}

fn device_context(device: &str) -> anyhow::Result<Context> {
    let config = DeviceConfig::from_str(device)
        .map_err(|e| anyhow!("invalid TPM device path {device}: {e}"))?;
    Ok(Context::new(TctiNameConf::Device(config))?)
}

fn build_context() -> anyhow::Result<Context> {
    if let Ok(tcti) = TctiNameConf::from_environment_variable() {
        return Ok(Context::new(tcti)?);
    }

    let mut failures = Vec::new();
    for device in present_devices() {
        if let Err(e) = device_is_writable(device) {
            failures.push(format!("{device}: {e}"));
            continue;
        }
        match device_context(device) {
            Ok(context) => return Ok(context),
            Err(e) => failures.push(format!("{device}: {e}")),
        }
    }

    if failures.is_empty() {
        return device_context(TPM_RAW_DEVICE);
    }

    Err(anyhow!(
        "could not open any TPM device ({}); gazed needs read/write access to the device node, \
         which most distributions restrict to the `tss` user and group",
        failures.join("; ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gaze_security::tpm::sealed_object_public;
    use std::sync::Mutex;

    // Serialize TPM tests: they share one TPM with very few transient-object slots.
    static TPM_LOCK: Mutex<()> = Mutex::new(());

    fn tss_error(code: u32) -> anyhow::Error {
        Err::<(), _>(tss_esapi::Error::Tss2Error(Tss2ResponseCode::from(code)))
            .context("TPM Load/Unseal failed")
            .context("could not unseal the template key")
            .unwrap_err()
    }

    #[test]
    fn a_key_the_tpm_rejects_is_permanent() {
        const INTEGRITY_PARAMETER_1: u32 = 0x1df;
        const BAD_AUTH_SESSION_1: u32 = 0x9a2;
        for code in [INTEGRITY_PARAMETER_1, BAD_AUTH_SESSION_1] {
            assert!(mark_if_permanent(tss_error(code)).is::<KeyUnusable>());
        }
    }

    #[test]
    fn a_busy_or_unreachable_tpm_is_worth_retrying() {
        const RETRY: u32 = 0x922;
        const TESTING: u32 = 0x90a;
        const LOCKOUT: u32 = 0x921;
        const TCTI_IO_ERROR: u32 = 0x000a_000a;
        for code in [RETRY, TESTING, LOCKOUT, TCTI_IO_ERROR] {
            assert!(!mark_if_permanent(tss_error(code)).is::<KeyUnusable>());
        }
        let io = anyhow::Error::from(std::io::Error::from_raw_os_error(libc::EIO));
        assert!(!mark_if_permanent(io.context("reading dek.blob")).is::<KeyUnusable>());
    }

    #[test]
    fn a_missing_key_with_encrypted_templates_is_permanent_and_explains_recovery() {
        let error = missing_key_error(Path::new("/state"));
        assert!(error.is::<KeyUnusable>());
        let message = format!("{error:#}");
        assert!(message.contains("/state"), "{message}");
        assert!(
            message.contains("Restore the key from a backup"),
            "{message}"
        );
    }

    #[test]
    fn a_damaged_key_file_is_permanent() {
        let (_temp, dir) = scratch();
        ensure_private_dir(&dir).unwrap();
        write_private_file(&dir.join(BUNDLE_FILE), b"GZDK1").unwrap();
        let error = read_sealed_blobs(&dir)
            .map_err(mark_if_permanent)
            .unwrap_err();
        assert!(error.is::<KeyUnusable>(), "{error:#}");
        assert!(format!("{error:#}").contains("invalid sealed-key bundle"));
    }

    #[test]
    fn incomplete_legacy_pair_never_generates_a_replacement() {
        let (_temp, dir) = scratch();
        ensure_private_dir(&dir).unwrap();
        write_private_file(&dir.join(PUB_FILE), b"public").unwrap();
        assert!(
            read_sealed_blobs(&dir)
                .unwrap_err()
                .to_string()
                .contains("incomplete")
        );
        assert!(!dir.join(BUNDLE_FILE).exists());
    }

    #[test]
    fn sealed_key_pair_is_published_as_one_private_bundle() {
        let (_temp, dir) = scratch();
        ensure_private_dir(&dir).unwrap();
        write_private_file(&dir.join(PUB_FILE), b"public").unwrap();
        write_private_file(&dir.join(PRIV_FILE), b"private").unwrap();
        persist_bundle(&dir, b"public", b"private").unwrap();
        assert_eq!(
            read_sealed_blobs(&dir).unwrap(),
            Some((b"public".to_vec(), b"private".to_vec()))
        );
        assert_eq!(mode_of(&dir.join(BUNDLE_FILE)), 0o600);
        assert!(!dir.join(PUB_FILE).exists());
        assert!(!dir.join(PRIV_FILE).exists());
        write_private_file(&dir.join(BUNDLE_FILE), b"GZDK1").unwrap();
        assert!(read_sealed_blobs(&dir).is_err());
    }

    #[test]
    fn device_probe_prefers_the_resource_manager() {
        assert_eq!(TPM_DEVICES, [TPM_RM_DEVICE, TPM_RAW_DEVICE]);

        let present = present_devices();
        for device in &present {
            assert!(Path::new(device).exists());
        }
        if Path::new(TPM_RM_DEVICE).exists() {
            assert_eq!(present.first().copied(), Some(TPM_RM_DEVICE));
        }
    }

    #[test]
    fn writability_probe_reports_missing_devices() {
        let err = device_is_writable("/dev/gaze-does-not-exist").expect_err("must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn writability_probe_reports_inaccessible_devices() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("tpm");
        std::fs::write(&path, b"").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let err = device_is_writable(path.to_str().unwrap()).expect_err("must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[test]
    #[ignore = "requires a usable TPM"]
    fn seal_unseal_round_trip() {
        let _guard = TPM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_temp, dir) = scratch();
        let first = load_or_create_dek(&dir, false).expect("seal");
        let second = load_or_create_dek(&dir, true).expect("unseal");
        assert_eq!(first, second, "reloading must yield the same DEK");
    }

    #[test]
    #[ignore = "requires a usable TPM"]
    fn full_daemon_workflow_encrypts_and_reloads() {
        use crate::crypto::EmbeddingCipher;
        use crate::users::UserDatabase;
        use gaze_vision::face::Spectrum;
        use ndarray::Array1;

        let _guard = TPM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let tpm_dir = root.join("tpm");
        let users_dir = root.join("users");
        let users = users_dir.to_str().unwrap();

        let dek = load_or_create_dek(&tpm_dir, false).expect("seal DEK");
        let mut db =
            UserDatabase::new_with_cipher(users, 4, Some(EmbeddingCipher::new(&dek))).unwrap();
        db.add_template(
            "alice",
            "work",
            "1",
            vec![(Array1::from_vec(vec![0.1, 0.2, 0.3]), Spectrum::Rgb)],
        )
        .unwrap();

        let plain = UserDatabase::new(users, 4).unwrap();
        assert_eq!(plain.get_user_embeddings("alice").map(|v| v.len()), Some(0));

        let dek2 = load_or_create_dek(&tpm_dir, true).expect("unseal DEK");
        assert_eq!(dek, dek2);
        let db2 =
            UserDatabase::new_with_cipher(users, 4, Some(EmbeddingCipher::new(&dek2))).unwrap();
        assert_eq!(db2.get_user_embeddings("alice").unwrap().len(), 1);
    }

    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("tpm");
        (temp, dir)
    }

    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    }

    #[test]
    fn the_state_directory_is_created_private() {
        let (_temp, dir) = scratch();

        ensure_private_dir(&dir).unwrap();

        assert!(dir.is_dir());
        assert_eq!(
            mode_of(&dir),
            0o700,
            "the sealed DEK must not be world-readable"
        );
    }

    #[test]
    fn a_loosened_state_directory_is_tightened_again() {
        use std::os::unix::fs::PermissionsExt;
        let (_temp, dir) = scratch();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        ensure_private_dir(&dir).unwrap();

        assert_eq!(mode_of(&dir), 0o700);
    }

    #[test]
    fn a_symlinked_state_directory_is_refused() {
        let (_temp, root) = scratch();
        std::fs::create_dir_all(root.join("real")).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(root.join("real"), &link).unwrap();

        let err = ensure_private_dir(&link).expect_err("a symlink could point anywhere");

        assert!(err.to_string().contains("not a private directory"), "{err}");
    }

    #[test]
    fn a_state_path_that_is_a_file_is_refused() {
        let (_temp, root) = scratch();
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("dek");
        std::fs::write(&file, b"not a directory").unwrap();

        assert!(ensure_private_dir(&file).is_err());
    }

    #[test]
    fn a_sealed_blob_is_written_owner_only_and_leaves_no_temporary_behind() {
        let (_temp, dir) = scratch();
        ensure_private_dir(&dir).unwrap();
        let path = dir.join(PRIV_FILE);

        write_private_file(&path, b"sealed").unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"sealed");
        assert_eq!(mode_of(&path), 0o600);
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "staging files left behind: {leftovers:?}"
        );
    }

    #[test]
    fn rewriting_a_sealed_blob_replaces_it_rather_than_failing() {
        let (_temp, dir) = scratch();
        ensure_private_dir(&dir).unwrap();
        let path = dir.join(PUB_FILE);

        write_private_file(&path, b"first").unwrap();
        write_private_file(&path, b"second").unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        assert_eq!(mode_of(&path), 0o600);
    }

    #[test]
    fn writing_into_a_missing_directory_reports_the_path_it_could_not_create() {
        let (_temp, dir) = scratch();
        let path = dir.join("nested").join(PRIV_FILE);

        let err = write_private_file(&path, b"sealed").expect_err("the parent does not exist");

        assert!(err.to_string().contains("failed to create"), "{err}");
    }

    #[test]
    fn the_sealed_object_template_is_a_marshallable_keyed_hash() {
        let public = sealed_object_public().expect("the template needs no TPM to build");

        assert!(
            matches!(&public, Public::KeyedHash { .. }),
            "sealing needs a keyed-hash object, not a key"
        );
        assert!(
            !public.marshall().unwrap().is_empty(),
            "the template has to survive a round trip through disk"
        );
    }

    #[test]
    fn a_sealed_object_template_round_trips_through_its_on_disk_form() {
        let public = sealed_object_public().unwrap();

        let bytes = public.marshall().unwrap();
        let parsed = Public::unmarshall(&bytes).unwrap();

        assert_eq!(parsed.marshall().unwrap(), bytes);
    }

    #[test]
    fn the_key_length_the_tpm_seals_matches_the_cipher_that_uses_it() {
        assert_eq!(
            KEY_LEN, 32,
            "sealing a DEK of a different size would break unseal"
        );
        assert_eq!(
            KEY_LEN,
            gaze_security::tpm::KEY_LEN,
            "the shared sealing primitive and the template cipher must agree on the key size"
        );
    }

    #[test]
    fn the_state_directory_lives_under_var_lib() {
        assert_eq!(STATE_DIR, "/var/lib/gaze/tpm");
        assert!(Path::new(STATE_DIR).is_absolute());
    }

    #[test]
    fn a_host_without_a_tpm_says_so_instead_of_failing_obscurely() {
        if !present_devices().is_empty() || tcti_override_present() {
            return;
        }
        let (_temp, dir) = scratch();

        let err = load_or_create_dek(&dir, false).expect_err("there is no TPM to seal against");
        let message = err.to_string();

        assert!(message.contains("no TPM device found"), "{message}");
        assert!(message.contains(TPM_RM_DEVICE), "{message}");
        assert!(message.contains(TPM_RAW_DEVICE), "{message}");
        assert!(
            !dir.exists(),
            "the state directory should not be created when there is no TPM"
        );
    }
}
