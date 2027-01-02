// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

mod align;
mod crypto;
mod daemon;
mod duress;
mod liveness;
pub mod models;
mod orientation;
mod preview;
mod recognize;
mod tpm;
pub mod users;

use crate::users::UserDatabase;
use daemon::AuthDaemon;
use gaze_core::config::{CONFIG_PATH, Config, MODELS_DIR, USERS_DIR};
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use zbus::connection::Builder;

fn warn_on_ir_misconfig(cameras: &gaze_core::config::CameraConfig) {
    if let Some((node, resolved)) = ir_misconfig_diagnostic(
        cameras.ir.trim(),
        cameras.emitter_enabled,
        &mut |ir| gaze_vision::camera::resolve_node(ir),
        &mut |node| std::path::Path::new(&node).exists(),
    ) {
        if let Some(resolved) = resolved {
            warn!(
                node = node,
                resolved = resolved,
                "resolved cameras.ir device node does not exist; IR capture will fail until it appears"
            );
        } else {
            warn!(
                node = node,
                "could not resolve a physical V4L2 device node for cameras.ir; the IR emitter will not be driven"
            );
        }
    } else if !cameras.ir.trim().is_empty() {
        // Resolved and present, or unresolvable with the emitter off: nothing to warn about.
    } else if cameras.emitter_enabled {
        warn!(
            "cameras.emitter_enabled is set but cameras.ir is empty; the IR emitter will not be used"
        );
    }
}

fn ir_misconfig_diagnostic(
    ir: &str,
    emitter_enabled: bool,
    resolve: &mut dyn FnMut(&str) -> Option<String>,
    exists: &mut dyn FnMut(&str) -> bool,
) -> Option<(String, Option<String>)> {
    if ir.is_empty() {
        return None;
    }
    match resolve(ir) {
        // A missing node breaks IR capture whether or not the emitter is driven.
        Some(node) => {
            if !exists(&node) {
                Some((ir.to_string(), Some(node)))
            } else {
                None
            }
        }
        // Only the emitter needs a physical V4L2 node, so stay quiet when it is off.
        None => {
            if emitter_enabled {
                Some((ir.to_string(), None))
            } else {
                None
            }
        }
    }
}

fn harden_process() -> anyhow::Result<()> {
    unsafe { libc::umask(0o077) };
    let no_core = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    anyhow::ensure!(
        unsafe { libc::setrlimit(libc::RLIMIT_CORE, &no_core) } == 0,
        "cannot disable core dumps: {}",
        std::io::Error::last_os_error()
    );
    let not_dumpable: libc::c_ulong = 0;
    anyhow::ensure!(
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, not_dumpable) } == 0,
        "cannot mark gazed non-dumpable: {}",
        std::io::Error::last_os_error()
    );
    Ok(())
}

fn main() -> anyhow::Result<()> {
    harden_process()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args: Vec<_> = std::env::args_os().skip(1).collect();
    anyhow::ensure!(
        args.is_empty() || (args.len() == 1 && args[0] == "--migrate-legacy-templates"),
        "unknown argument; supported maintenance option: --migrate-legacy-templates"
    );
    Config::migrate_file(CONFIG_PATH);
    let config_file = std::fs::read(CONFIG_PATH).ok();
    let config = match Config::load() {
        Err(error) if !retry_may_help(&error) => stop_until_fixed(format!(
            "cannot load {CONFIG_PATH}. Fix the file, then run `{}`: {error:#}",
            gaze_core::init::InitSystem::detect().restart()
        )),
        result => result?,
    };
    let rgb_opt_in = config.cameras.nonphysical_rgb_opt_in();
    if rgb_opt_in.allow_untrusted_writers {
        warn!(
            "cameras.allow_untrusted_rgb_writers is set: any process that can write the RGB \
             node can feed it frames and pass face authentication"
        );
    }
    let _store_lock = UserDatabase::lock_store(std::path::Path::new(USERS_DIR))?;
    if let Some(warning) = gaze_security::storage::encryption_warning(
        gaze_security::storage::disk_encryption_for_paths(&[
            std::path::Path::new(USERS_DIR),
            std::path::Path::new(tpm::STATE_DIR),
            std::path::Path::new(gaze_security::keyring::STORE_DIR),
            std::path::Path::new(gaze_security::keyring::KWALLET_STORE_DIR),
        ]),
    ) {
        warn!("{warning}");
    }
    if args.len() == 1 && args[0] == "--migrate-legacy-templates" {
        let db =
            UserDatabase::new_unloaded(USERS_DIR, config.enrollment.max_templates as usize, None)?;
        let dek = tpm::load_or_create_dek(
            std::path::Path::new(tpm::STATE_DIR),
            db.has_encrypted_templates()?,
        )?;
        let cipher = crypto::EmbeddingCipher::new(&dek);
        let migrated = db.migrate_legacy_with(&cipher)?;
        info!(
            migrated,
            "Migrated templates to owner-bound encryption; restart gazed"
        );
        return Ok(());
    }
    if !gaze_core::cpu::supports_inference() {
        error!(
            "{}. {}",
            gaze_core::cpu::UNSUPPORTED_CPU_MESSAGE,
            gaze_core::cpu::UNSUPPORTED_CPU_FIX
        );
        std::process::exit(i32::from(gaze_core::cpu::EXIT_UNSUPPORTED_CPU));
    }

    gaze_vision::inference::prepare_environment(&config.inference)?;
    // OpenCV's TBB backend otherwise spawns a worker thread per logical CPU just for
    // small frame resizes; one thread is faster and avoids idle worker threads and arenas.
    if let Err(error) = opencv::core::set_num_threads(1) {
        warn!("failed to limit OpenCV to one thread: {error}");
    }
    run(config, config_file)
}

// The systemd units and the dinit wrapper do not restart gazed after this status.
const EXIT_NEEDS_REPAIR: u8 = 77;

fn stop_until_fixed(message: impl std::fmt::Display) -> ! {
    error!("{message}");
    std::process::exit(i32::from(EXIT_NEEDS_REPAIR));
}

fn retry_may_help(error: &anyhow::Error) -> bool {
    use std::io::ErrorKind;
    error.downcast_ref::<std::io::Error>().is_some_and(|error| {
        !matches!(
            error.kind(),
            ErrorKind::InvalidData | ErrorKind::InvalidInput | ErrorKind::Unsupported
        )
    })
}

#[tokio::main(worker_threads = 2)]
async fn run(mut config: Config, mut config_file: Option<Vec<u8>>) -> anyhow::Result<()> {
    gaze_vision::inference::initialize_runtime(&config.inference)?;

    info!("Initializing Gaze Daemon...");

    let t_load = std::time::Instant::now();

    let security = &config.security;

    info!(
        level = ?security,
        detector = security.detector(),
        recognizer = security.recognizer(),
        rgb_threshold = security.rgb_threshold(),
        ir_threshold = security.ir_threshold(),
        "Loaded security config"
    );
    info!(
        execution_provider = config.inference.execution_provider,
        device = config.inference.device,
        "Loaded inference config"
    );

    let (det_path, rec_path) =
        models::ensure_models(MODELS_DIR, security.detector(), security.recognizer())?;

    let sessions = daemon::ModelSessions::load(&det_path, &rec_path, &config)?;

    let liveness_detector = if daemon::rgb_liveness_needed(&config) {
        let path = models::ensure_liveness_model(MODELS_DIR)?;
        Some(liveness::LivenessDetector::new_with_inference(
            &path,
            &config.inference,
        )?)
    } else {
        None
    };

    let ir_liveness_needed = config.liveness.ir_model_enabled();
    let ir_liveness = if ir_liveness_needed {
        daemon::load_cached_ir_liveness(&config.inference).unwrap_or_else(|e| {
            warn!("{}: {e}", daemon::IR_LIVENESS_LOAD_FAILED);
            None
        })
    } else {
        None
    };

    let eye_state_needed = config.duress.enabled || config.auth.require_attention;
    let eye_state = if eye_state_needed {
        daemon::load_cached_eye_state(&config.inference).unwrap_or_else(|e| {
            warn!("{}: {e}", daemon::EYE_STATE_LOAD_FAILED);
            None
        })
    } else {
        None
    };
    let fetch_ir_liveness = ir_liveness_needed && ir_liveness.is_none();
    let fetch_eye_state = eye_state_needed && eye_state.is_none();
    let inference = config.inference.clone();

    let users_dir = std::path::Path::new(USERS_DIR);
    let recorded_format = UserDatabase::recorded_format(users_dir)?;
    let upgraded_store = recorded_format.is_none() && users_dir.exists();
    let mut record_store_format = true;
    if config.storage.encrypt_templates
        && upgraded_store
        && !tpm::available()
        && !UserDatabase::new_unloaded(USERS_DIR, config.enrollment.max_templates as usize, None)?
            .has_encrypted_templates()?
    {
        warn!(
            "Template encryption is now on by default, but this machine has no TPM; keeping the existing plaintext templates working with encryption off"
        );
        config.storage.encrypt_templates = false;
        config.storage.unlock_gnome_keyring = false;
        config.storage.unlock_kwallet = false;
        let managed =
            std::fs::symlink_metadata(CONFIG_PATH).is_ok_and(|meta| meta.file_type().is_symlink());
        if managed {
            record_store_format = false;
        } else if let Err(e) = config.save_to(CONFIG_PATH) {
            warn!("Could not record encrypt_templates = false in {CONFIG_PATH}: {e}");
            record_store_format = false;
        } else {
            config_file = std::fs::read(CONFIG_PATH).ok();
        }
    }

    if !config.storage.encrypt_templates {
        warn!(
            "Face-template encryption is disabled: biometrics are stored in plaintext. Enable [storage] encrypt_templates with a usable TPM, and protect state storage with full-disk encryption."
        );
    }
    let dek = if config.storage.encrypt_templates {
        if !tpm::available() {
            stop_until_fixed(
                "template encryption is enabled ([storage] encrypt_templates) but this machine has no TPM, so the daemon is refusing to start rather than write unprotected biometric data. Set encrypt_templates = false to accept plaintext storage",
            );
        }
        let encrypted_templates_exist =
            UserDatabase::new_unloaded(USERS_DIR, config.enrollment.max_templates as usize, None)?
                .has_encrypted_templates()?;
        let dek = match tpm::load_or_create_dek(
            std::path::Path::new(tpm::STATE_DIR),
            encrypted_templates_exist,
        ) {
            Ok(dek) => dek,
            Err(e) => {
                let message = format!(
                    "template encryption is enabled ([storage] encrypt_templates) but its \
                     TPM-sealed key is not available, so the daemon is refusing to start rather \
                     than write unprotected biometric data: {e:#}"
                );
                if e.is::<tpm::KeyUnusable>() {
                    stop_until_fixed(message);
                }
                anyhow::bail!(message);
            }
        };
        info!("Template encryption enabled (AES-256-GCM under a TPM-sealed key)");
        Some(dek)
    } else {
        None
    };

    let encrypt_templates = config.storage.encrypt_templates;
    let mut db = UserDatabase::new_unloaded(
        USERS_DIR,
        config.enrollment.max_templates as usize,
        dek.as_ref().map(|dek| crypto::EmbeddingCipher::new(dek)),
    )?;
    if let Some(dek) = &dek {
        // Only stores never committed as encrypted may be bound here, so plaintext
        // planted into an encrypted store is still rejected below.
        if recorded_format != Some(users::StoreFormat::Encrypted) {
            let migrated = match db.migrate_legacy_with(&crypto::EmbeddingCipher::new(dek)) {
                Err(error) if !retry_may_help(&error) => {
                    stop_until_fixed(format!("cannot encrypt the existing templates: {error:#}"))
                }
                result => result?,
            };
            if migrated > 0 {
                info!(
                    migrated,
                    "Bound existing templates to owner-checked TPM encryption"
                );
            }
        }
        match db.require_bound_templates() {
            Err(error) if !retry_may_help(&error) => stop_until_fixed(format!("{error:#}")),
            result => result?,
        }
    }

    if !encrypt_templates && db.has_encrypted_templates()? {
        // Without the TPM the templates stay unreadable, but refusing to start would also
        // block the troubleshooting fix of turning encryption off when the TPM is gone.
        match tpm::load_or_create_dek(std::path::Path::new(tpm::STATE_DIR), true)
            .and_then(|dek| db.decrypt_all_with(&crypto::EmbeddingCipher::new(&dek)))
        {
            Ok(n) => {
                info!(
                    decrypted = n,
                    "Decrypted templates after encryption was disabled"
                );
            }
            Err(e) => warn!(
                "template encryption is disabled but encrypted templates remain and could not \
                 be decrypted, so those faces will not match until they are re-enrolled: {e}"
            ),
        }
    }

    if record_store_format {
        let format = if encrypt_templates {
            users::StoreFormat::Encrypted
        } else {
            users::StoreFormat::Plain
        };
        if let Err(e) = UserDatabase::record_format(users_dir, format) {
            warn!("Could not record the template store format: {e}");
        }
    }

    let adopted = db.adopt_untagged_templates(security.recognizer())?;
    if adopted > 0 {
        info!(
            adopted,
            recognizer = security.recognizer(),
            "Recorded the recognizer for existing templates"
        );
    }
    db.use_recognizer(security.recognizer())?;

    for cameras in config.cameras.systems() {
        warn_on_ir_misconfig(&cameras);
    }

    let resume_pending = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let resume_seen = Arc::new(std::sync::atomic::AtomicBool::new(
        daemon::resume_seen_marker_exists(),
    ));
    let (sleeping_tx, sleeping) = tokio::sync::watch::channel(false);
    let lock_epochs: daemon::LockEpochs = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let claim_state: daemon::ClaimStateHandle = Arc::new(Mutex::new(None));
    let active_cancel: daemon::ActiveCancelHandle = Arc::new(Mutex::new(None));
    let pam_internal: daemon::PamInternalSets =
        Arc::new(Mutex::new(std::collections::HashMap::new()));
    let camera_lease: daemon::CameraLease = Arc::new(Mutex::new(()));
    let warm_ir: daemon::WarmIrHandle = Arc::new(std::sync::Mutex::new(None));
    let settings = daemon::ConfigState::new(config).tracking_file(CONFIG_PATH, config_file);
    let wake_prewarm = daemon::WakePrewarm {
        warm_ir: warm_ir.clone(),
        settings: settings.clone(),
        camera_lease: camera_lease.clone(),
        sleeping: sleeping.clone(),
    };

    let daemon = AuthDaemon {
        models: Arc::new(std::sync::Mutex::new(sessions)),
        liveness: Arc::new(Mutex::new(liveness_detector)),
        ir_liveness: Arc::new(Mutex::new(ir_liveness)),
        eye_state: Arc::new(Mutex::new(eye_state)),
        duress_lockout: Arc::new(duress::DuressLockout::new(duress::DURESS_DIR)),
        db: Arc::new(Mutex::new(db)),
        settings,
        claim_state: claim_state.clone(),
        active_cancel: active_cancel.clone(),
        pam_internal: pam_internal.clone(),
        camera_lease: camera_lease.clone(),
        resume_pending: resume_pending.clone(),
        resume_seen: resume_seen.clone(),
        sleeping,
        warm_ir,
        lock_epochs: lock_epochs.clone(),
        benchmark_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        rt_handle: tokio::runtime::Handle::current(),
    };

    if fetch_ir_liveness {
        let inference = inference.clone();
        daemon::start_optional_model_fetch(
            &daemon.rt_handle,
            &daemon::IR_LIVENESS_FETCH,
            daemon.ir_liveness.clone(),
            daemon::IR_LIVENESS_LOAD_FAILED,
            move || daemon::load_ir_liveness(&inference),
        );
    }
    if fetch_eye_state {
        daemon::start_optional_model_fetch(
            &daemon.rt_handle,
            &daemon::EYE_STATE_FETCH,
            daemon.eye_state.clone(),
            daemon::EYE_STATE_LOAD_FAILED,
            move || daemon::load_eye_state(&inference),
        );
    }

    daemon::watch_deleted_accounts(daemon.db.clone(), daemon.duress_lockout.clone());

    info!(elapsed = ?t_load.elapsed(), "Models & user DB loaded");

    let conn = Builder::system()
        .serve_at("/com/gundulabs/Gaze", daemon)
        .build()
        .await?;

    let resume_watcher = tokio::spawn(daemon::watch_resume(
        conn.clone(),
        resume_pending,
        resume_seen,
        sleeping_tx,
        Some(wake_prewarm),
    ));
    let lock_watcher = tokio::spawn(daemon::watch_session_locks(conn.clone(), lock_epochs));

    // No client can claim before the well-known name exists, so subscribing here is what makes
    // the watcher airtight. Fatal by design, so systemd restarts rather than stranding claims.
    let claim_owners = daemon::subscribe_claim_owners(&conn).await?;
    let claim_watcher = tokio::spawn(daemon::watch_claim_owner(
        claim_owners,
        claim_state,
        active_cancel,
        pam_internal,
    ));

    conn.request_name("com.gundulabs.Gaze").await?;

    info!("Gaze Daemon listening on System Bus");
    let (watcher, result) = tokio::select! {
        result = resume_watcher => ("PrepareForSleep watcher", result),
        result = lock_watcher => ("session LockedHint watcher", result),
        result = claim_watcher => ("NameOwnerChanged watcher", result),
    };
    match result {
        Ok(Ok(())) => anyhow::bail!("{watcher} exited unexpectedly"),
        Ok(Err(e)) => anyhow::bail!("{watcher} failed: {e}"),
        Err(e) => anyhow::bail!("{watcher} panicked: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{ir_misconfig_diagnostic, retry_may_help};
    use gaze_core::config::Config;

    #[test]
    fn a_malformed_config_is_not_worth_retrying() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        for contents in [
            b"[security\n".as_slice(),
            b"[cameras]\nrgb = 3\n",
            b"[security]\nlevel = \"\xff\"\n",
        ] {
            std::fs::write(&path, contents).unwrap();
            let error = Config::load_from(path.to_str().unwrap()).unwrap_err();
            assert!(!retry_may_help(&error), "{error:#}");
        }
    }

    #[test]
    fn a_failed_read_is_worth_retrying() {
        let error = anyhow::Error::from(std::io::Error::from_raw_os_error(libc::EIO))
            .context("reading the config");
        assert!(retry_may_help(&error));
        assert!(!retry_may_help(&anyhow::anyhow!(
            "template cannot be decrypted"
        )));
    }

    fn no_resolve(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn empty_ir_never_warns_from_the_diagnostic() {
        for emitter in [false, true] {
            assert_eq!(
                ir_misconfig_diagnostic("", emitter, &mut no_resolve, &mut |_| true,),
                None,
                "empty ir is the caller's empty-emitter branch, not this one"
            );
        }
    }

    #[test]
    fn missing_node_warns_with_or_without_the_emitter() {
        for emitter in [false, true] {
            assert_eq!(
                ir_misconfig_diagnostic(
                    "/dev/video2",
                    emitter,
                    &mut |_| Some("/dev/video2".to_string()),
                    &mut |_| false,
                ),
                Some(("/dev/video2".to_string(), Some("/dev/video2".to_string())))
            );
        }
    }

    #[test]
    fn present_node_is_quiet() {
        assert_eq!(
            ir_misconfig_diagnostic(
                "/dev/video2",
                true,
                &mut |_| Some("/dev/video2".to_string()),
                &mut |_| true,
            ),
            None
        );
    }

    #[test]
    fn unresolvable_source_warns_only_when_the_emitter_needs_it() {
        assert_eq!(
            ir_misconfig_diagnostic(
                "pipewiresrc target-object=x",
                true,
                &mut no_resolve,
                &mut |_| true
            ),
            Some(("pipewiresrc target-object=x".to_string(), None))
        );
        assert_eq!(
            ir_misconfig_diagnostic(
                "pipewiresrc target-object=x",
                false,
                &mut no_resolve,
                &mut |_| true
            ),
            None
        );
    }
}
