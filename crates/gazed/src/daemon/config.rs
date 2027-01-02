// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use tokio::sync::{OwnedRwLockReadGuard, RwLock};

/// Applied settings; read guards pin their model generation through teardown.
#[derive(Clone)]
pub struct ConfigState {
    current: Arc<RwLock<Config>>,
    updates: Arc<Mutex<()>>,
    file: Option<Arc<TrackedFile>>,
}

pub(super) struct TrackedFile {
    path: String,
    contents: std::sync::Mutex<Option<Vec<u8>>>,
}

impl TrackedFile {
    fn ensure_unchanged(&self) -> fdo::Result<()> {
        let on_disk = std::fs::read(&self.path).ok();
        if on_disk
            != *self
                .contents
                .lock()
                .unwrap_or_else(|error| error.into_inner())
        {
            return Err(fdo::Error::Failed(format!(
                "{} changed on disk after gazed loaded it, and saving now would overwrite that \
                 change. Run `{}` to load it, then try again.",
                self.path,
                gaze_core::init::InitSystem::detect().restart()
            )));
        }
        Ok(())
    }

    fn save(&self, config: &Config) -> anyhow::Result<()> {
        self.ensure_unchanged()?;
        config.save_to(&self.path)?;
        *self
            .contents
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = std::fs::read(&self.path).ok();
        Ok(())
    }
}

impl ConfigState {
    pub fn new(mut config: Config) -> Self {
        if config.clamp_keyring() {
            warn!(
                path = CONFIG_PATH,
                "keyring unlock needs encryption and liveness; ignoring the keyring options"
            );
        }
        Self {
            current: Arc::new(RwLock::new(config)),
            updates: Arc::new(Mutex::new(())),
            file: None,
        }
    }

    pub fn tracking_file(mut self, path: &str, loaded: Option<Vec<u8>>) -> Self {
        self.file = Some(Arc::new(TrackedFile {
            path: path.to_string(),
            contents: std::sync::Mutex::new(loaded),
        }));
        self
    }

    pub(super) fn tracked_file(&self) -> Option<Arc<TrackedFile>> {
        self.file.clone()
    }

    pub(super) async fn read(&self) -> OwnedRwLockReadGuard<Config> {
        self.current.clone().read_owned().await
    }

    /// Register cancellation before taking this guard; keep it through capture teardown.
    pub(super) async fn for_run(
        &self,
        cancel: &mut oneshot::Receiver<()>,
    ) -> fdo::Result<OwnedRwLockReadGuard<Config>> {
        let config = tokio::select! {
            biased;
            _ = &mut *cancel => return Err(fdo::Error::Failed("capture cancelled".into())),
            config = self.read() => config,
        };
        if cancel.try_recv() != Err(oneshot::error::TryRecvError::Empty) {
            return Err(fdo::Error::Failed("capture cancelled".into()));
        }
        Ok(config)
    }

    async fn apply<P: Send + 'static>(
        &self,
        rt_handle: &tokio::runtime::Handle,
        active_cancel: &ActiveCancelHandle,
        prepare: impl FnOnce(Config) -> fdo::Result<(Config, P)> + Send + 'static,
        commit: impl FnOnce(&Config, P) -> fdo::Result<()> + Send + 'static,
    ) -> fdo::Result<()> {
        let update = self.updates.clone().lock_owned().await;
        let current = self.read().await.clone();
        // D-Bus handlers run on zbus's runtime, so blocking work must use the stored Tokio handle.
        // Retain serialization if cancellation leaves the preparation worker running.
        let (requested, prepared, update) = rt_handle
            .spawn_blocking(move || {
                let (requested, prepared) = prepare(current)?;
                Ok::<_, fdo::Error>((requested, prepared, update))
            })
            .await
            .map_err(|e| fdo::Error::Failed(format!("Config preparation task failed: {e}")))??;

        // Queue the writer before cancellation so new runs cannot enter the old snapshot.
        let write = self.current.clone().write_owned();
        tokio::pin!(write);
        let current = match futures::poll!(&mut write) {
            std::task::Poll::Ready(current) => current,
            std::task::Poll::Pending => {
                if let Some(cancel) = active_cancel.lock().await.take() {
                    let _ = cancel.send(());
                }
                write.await
            }
        };

        rt_handle
            .spawn_blocking(move || {
                // Keep both locks in the worker even if the requesting D-Bus task is dropped.
                let _update = update;
                let mut current = current;
                commit(&requested, prepared)?;
                *current = requested;
                Ok(())
            })
            .await
            .map_err(|e| fdo::Error::Failed(format!("Config commit task failed: {e}")))?
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ModelReloads {
    detector: bool,
    recognizer: bool,
    liveness: bool,
    inference: bool,
}

impl ModelReloads {
    fn between(loaded: &Config, requested: &Config) -> Self {
        let inference = loaded.inference.execution_provider
            != requested.inference.execution_provider
            || loaded.inference.device != requested.inference.device;
        Self {
            detector: inference || loaded.security.detector() != requested.security.detector(),
            recognizer: inference
                || loaded.security.recognizer() != requested.security.recognizer(),
            liveness: rgb_liveness_needed(loaded) != rgb_liveness_needed(requested)
                || (inference && rgb_liveness_needed(requested)),
            inference,
        }
    }
}

pub(super) fn gdm_override_error(
    action: &str,
    path: &std::path::Path,
    err: std::io::Error,
) -> fdo::Error {
    if matches!(
        err.kind(),
        std::io::ErrorKind::ReadOnlyFilesystem | std::io::ErrorKind::PermissionDenied
    ) {
        return fdo::Error::Failed(format!(
            "Failed to {action} {}: {err}. The GDM dconf database is read-only, \
             so it is managed by your system configuration rather than by Gaze; \
             on NixOS set `services.gaze.gnome.gdmFaceLogin` instead.",
            path.display()
        ));
    }
    fdo::Error::Failed(format!("Failed to {action} {}: {err}", path.display()))
}

const SHARED_UMASK: libc::mode_t = 0o022;
const SHARED_DIR_MODE: u32 = 0o755;
const SHARED_FILE_MODE: u32 = 0o644;

fn with_shared_umask(command: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::unix::process::CommandExt;
    unsafe {
        command.pre_exec(|| {
            libc::umask(SHARED_UMASK);
            Ok(())
        })
    }
}

fn create_shared_dir(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(SHARED_DIR_MODE))
}

fn write_shared_file(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(SHARED_FILE_MODE)
        .open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(SHARED_FILE_MODE))?;
    file.write_all(contents.as_bytes())
}

fn share_compiled_db(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.permissions().mode() & 0o044 != 0o044 => {
            std::fs::set_permissions(
                path,
                std::fs::Permissions::from_mode(meta.permissions().mode() | 0o044),
            )
        }
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// `dconf update` would make every open GNOME session reload all its settings.
fn compile_db_command(
    compiled: &std::path::Path,
    keyfiles: &std::path::Path,
) -> std::process::Command {
    let mut command = std::process::Command::new("dconf");
    command.arg("compile").arg(compiled).arg(keyfiles);
    command
}

pub(super) fn write_gdm_face_auth(enabled: bool) -> fdo::Result<bool> {
    let path = std::path::Path::new(GDM_FACE_OVERRIDE_PATH);
    // Already in the requested state elsewhere, so don't write a read-only /etc.
    if !path.exists() && gdm_face_auth_from_dconf() == Some(enabled) {
        info!(enabled, "GDM face authentication already set outside Gaze");
        return Ok(enabled);
    }

    if enabled {
        if let Some(parent) = path.parent()
            && !parent.is_dir()
        {
            create_shared_dir(parent).map_err(|e| gdm_override_error("create", parent, e))?;
        }
        write_shared_file(path, GDM_DCONF_OVERRIDE_CONTENT)
            .map_err(|e| gdm_override_error("write", path, e))?;
    } else if path.exists() {
        std::fs::remove_file(path).map_err(|e| gdm_override_error("remove", path, e))?;
    }

    if let Some(keyfiles) = path.parent().filter(|dir| dir.is_dir()) {
        let compiled = keyfiles.with_file_name(GDM_DCONF_PROFILE);
        let status = with_shared_umask(&mut compile_db_command(&compiled, keyfiles))
            .status()
            .map_err(|e| fdo::Error::Failed(format!("Failed to run dconf compile: {e}")))?;
        if !status.success() {
            return Err(fdo::Error::Failed(format!(
                "dconf compile exited with status {}",
                status.code().unwrap_or(-1)
            )));
        }
        share_compiled_db(&compiled).map_err(|e| gdm_override_error("share", &compiled, e))?;
    }

    // GDM's own user db outranks the system db the override lives in.
    if let Some(effective) = gdm_face_auth_from_dconf()
        && effective != enabled
    {
        let source = gdm_greeter_dconf_source(GDM_DCONF_FACE_AUTH_KEY)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "another dconf system-db".to_string());
        return Err(fdo::Error::Failed(format!(
            "Updated the Gaze override, but GDM still resolves face login as {effective} \
             because {source} sets it; clear the key there"
        )));
    }

    info!(enabled, "Updated GDM face authentication override");
    Ok(enabled)
}

pub(super) async fn run_gdm_task<T: Send + 'static>(
    rt_handle: &tokio::runtime::Handle,
    action: &str,
    task: impl FnOnce() -> fdo::Result<T> + Send + 'static,
) -> fdo::Result<T> {
    rt_handle
        .spawn_blocking(task)
        .await
        .map_err(|e| fdo::Error::Failed(format!("Failed to {action} GDM face login: {e}")))?
}

struct PreparedConfig {
    reload: ModelReloads,
    models: ModelSessions,
    liveness: Option<LivenessDetector>,
    cipher: Option<crate::crypto::EmbeddingCipher>,
}

const EXIT_RUNTIME_RESTART: i32 = 75;

fn schedule_runtime_restart() {
    info!(
        "The new acceleration settings need a different ONNX Runtime; restarting gazed to load it"
    );
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(1));
        std::process::exit(EXIT_RUNTIME_RESTART);
    });
}

impl PreparedConfig {
    fn load(
        current: &Config,
        requested: &Config,
        current_models: &ModelSessions,
        store: &Mutex<UserDatabase>,
    ) -> fdo::Result<Self> {
        let reload = ModelReloads::between(current, requested);
        let add_rgb = rgb_models_needed(requested) && current_models.rgb.is_none();
        let add_ir = ir_models_needed(requested) && current_models.ir.is_none();
        let mut models = current_models.clone();
        if !rgb_models_needed(requested) {
            models.rgb = None;
        }
        if !ir_models_needed(requested) {
            models.ir = None;
        }
        let security = &requested.security;
        info!(
            ?reload,
            detector = security.detector(),
            recognizer = security.recognizer(),
            execution_provider = requested.inference.execution_provider,
            device = requested.inference.device,
            "Preparing model settings"
        );
        let paths = if reload.detector || reload.recognizer || add_rgb || add_ir {
            Some(
                crate::models::ensure_models(
                    gaze_core::config::MODELS_DIR,
                    security.detector(),
                    security.recognizer(),
                )
                .map_err(|e| fdo::Error::Failed(format!("Failed to ensure models: {e}")))?,
            )
        } else {
            None
        };
        if let Some((detector, recognizer)) = paths.as_ref() {
            for (spectrum, capture) in models
                .rgb
                .iter_mut()
                .map(|capture| ("RGB", capture))
                .chain(models.ir.iter_mut().map(|capture| ("IR", capture)))
            {
                if reload.detector {
                    capture.detector = Arc::new(std::sync::Mutex::new(
                        FaceDetector::new_with_inference(detector, &requested.inference).map_err(
                            |e| {
                                fdo::Error::Failed(format!(
                                    "Failed to load {spectrum} detector: {e}"
                                ))
                            },
                        )?,
                    ));
                }
                if reload.recognizer {
                    capture.recognizer = Arc::new(Mutex::new(
                        FaceRecognizer::new_with_inference(recognizer, &requested.inference)
                            .map_err(|e| {
                                fdo::Error::Failed(format!(
                                    "Failed to load {spectrum} recognizer: {e}"
                                ))
                            })?,
                    ));
                }
            }
            if add_rgb {
                models.rgb = Some(
                    CaptureModels::load(detector, recognizer, &requested.inference).map_err(
                        |e| fdo::Error::Failed(format!("Failed to load RGB models: {e:#}")),
                    )?,
                );
            }
            if add_ir {
                models.ir = Some(
                    CaptureModels::load(detector, recognizer, &requested.inference).map_err(
                        |e| fdo::Error::Failed(format!("Failed to load IR models: {e:#}")),
                    )?,
                );
            }
        }
        let liveness = if reload.liveness && rgb_liveness_needed(requested) {
            let path = crate::models::ensure_liveness_model(gaze_core::config::MODELS_DIR)
                .map_err(|e| fdo::Error::Failed(format!("Failed to ensure liveness model: {e}")))?;
            Some(
                LivenessDetector::new_with_inference(&path, &requested.inference).map_err(|e| {
                    fdo::Error::Failed(format!("Failed to load liveness model: {e}"))
                })?,
            )
        } else {
            None
        };
        let cipher = if current.storage.encrypt_templates != requested.storage.encrypt_templates {
            let state_dir = std::path::Path::new(crate::tpm::STATE_DIR);
            let dek = store
                .blocking_lock()
                .has_encrypted_templates()
                .and_then(|exist| crate::tpm::load_or_create_dek(state_dir, exist))
                .map_err(|e| {
                    fdo::Error::Failed(format!("cannot change template encryption: {e:#}"))
                })?;
            Some(crate::crypto::EmbeddingCipher::new(&dek))
        } else {
            None
        };
        Ok(Self {
            reload,
            models,
            liveness,
            cipher,
        })
    }
}

fn settings_error(error: anyhow::Error) -> fdo::Error {
    error.downcast::<fdo::Error>().unwrap_or_else(|error| {
        fdo::Error::Failed(format!(
            "Failed to apply template storage settings: {error}"
        ))
    })
}

impl AuthDaemon {
    /// A size of zero by zero means automatic; `None` keeps the stored size.
    pub(super) async fn replace_config(
        &self,
        config: zbus::OwnedVariant,
        unlock_gnome_keyring: bool,
        unlock_kwallet: bool,
        ir_frame_size: Option<(u32, u32)>,
    ) -> fdo::Result<()> {
        let mut config = gaze_core::dbus::config_update_from_property(config, unlock_gnome_keyring)
            .map_err(|e| fdo::Error::InvalidArgs(e.to_string()))?;
        config.storage.unlock_kwallet = unlock_kwallet;
        config
            .storage
            .validate_keyring(&config.liveness)
            .map_err(|e| fdo::Error::InvalidArgs(e.to_string()))?;
        self.apply_config(move |current| {
            config.cameras.set_ir_frame_size(match ir_frame_size {
                Some(size) => (size != (0, 0)).then_some(size),
                None => current.cameras.ir_frame_size(),
            });
            config.cameras.auto_rotate = current.cameras.auto_rotate;
            Ok(config)
        })
        .await
    }

    pub(super) async fn apply_config(
        &self,
        update: impl FnOnce(Config) -> fdo::Result<Config> + Send + 'static,
    ) -> fdo::Result<()> {
        let db = self.db.clone();
        let prepare_db = db.clone();
        let models = self.models.clone();
        let current_models = models.clone();
        let liveness = self.liveness.clone();
        let eye_state = self.eye_state.clone();
        let ir_liveness = self.ir_liveness.clone();
        clear_warm_ir(&self.warm_ir);
        let file = self.settings.tracked_file();
        let check_file = file.clone();
        self.settings
            .apply(
                &self.rt_handle,
                &self.active_cancel,
                move |current| {
                    if let Some(file) = &check_file {
                        file.ensure_unchanged()?;
                    }
                    let mut requested = update(current.clone())?;
                    requested.duress = current.duress.clone();
                    requested.auth.require_attention = current.auth.require_attention;
                    requested.auth.prewarm_ir_on_resume = current.auth.prewarm_ir_on_resume;
                    requested.auth.ssh_trusted_hosts = current.auth.ssh_trusted_hosts.clone();
                    requested.liveness.ir_model = current.liveness.ir_model;
                    requested.liveness.ir_threshold = current.liveness.ir_threshold;
                    requested.cameras.inherit_nonphysical_rgb(&current.cameras);
                    requested.cameras.inherit_ir_bridge_source(&current.cameras);
                    requested.cameras.inherit_fallback(&current.cameras);
                    requested
                        .security
                        .validate()
                        .and_then(|_| requested.enrollment.validate())
                        .and_then(|_| requested.inference.validate())
                        .and_then(|_| requested.liveness.validate())
                        .and_then(|_| requested.cameras.validate())
                        .and_then(|_| requested.auth.validate())
                        .and_then(|_| requested.storage.validate_keyring(&requested.liveness))
                        .map_err(|e| fdo::Error::InvalidArgs(e.to_string()))?;
                    let loaded = current_models
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .clone();
                    let prepared =
                        PreparedConfig::load(&current, &requested, &loaded, &prepare_db)?;
                    Ok((requested, prepared))
                },
                move |requested, prepared| {
                    let encryption_changed = prepared.cipher.is_some();
                    let mut store = db.blocking_lock();
                    let migrated = store
                        .apply_settings(
                            prepared.cipher,
                            requested.storage.encrypt_templates,
                            prepared
                                .reload
                                .recognizer
                                .then_some(requested.security.recognizer()),
                            requested.enrollment.max_templates as usize,
                            || match &file {
                                Some(file) => file.save(requested),
                                None => requested.save_to(CONFIG_PATH),
                            },
                        )
                        .map_err(settings_error)?;
                    if encryption_changed {
                        let format = if requested.storage.encrypt_templates {
                            crate::users::StoreFormat::Encrypted
                        } else {
                            crate::users::StoreFormat::Plain
                        };
                        if let Err(e) = store.record_store_format(format) {
                            warn!("Could not record the template store format: {e}");
                        }
                    }
                    drop(store);
                    if migrated > 0 {
                        info!(
                            migrated,
                            encrypted = requested.storage.encrypt_templates,
                            "Changed template encryption"
                        );
                    }

                    // No fallible work remains, and every model user has finished teardown.
                    *models.lock().unwrap_or_else(|error| error.into_inner()) = prepared.models;
                    if prepared.reload.liveness {
                        *liveness.blocking_lock() = prepared.liveness;
                    }
                    if prepared.reload.inference {
                        *eye_state.blocking_lock() = None;
                        *ir_liveness.blocking_lock() = None;
                    }
                    info!("Config reloaded successfully");
                    if prepared.reload.inference
                        && gaze_vision::inference::needs_restart_for(&requested.inference)
                    {
                        schedule_runtime_restart();
                    }
                    Ok(())
                },
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gaze_core::config::SecurityLevel;

    #[test]
    fn dconf_runs_with_a_shared_umask_under_a_private_one() {
        use std::os::unix::process::CommandExt;
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "umask"]);
        unsafe {
            command.pre_exec(|| {
                libc::umask(0o077);
                Ok(())
            });
        }
        let output = with_shared_umask(&mut command).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "0022");
    }

    #[test]
    fn only_the_gdm_database_is_recompiled() {
        let keyfiles = std::path::Path::new(GDM_FACE_OVERRIDE_PATH)
            .parent()
            .unwrap();
        let command = compile_db_command(&keyfiles.with_file_name(GDM_DCONF_PROFILE), keyfiles);
        assert_eq!(command.get_program(), "dconf");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["compile", "/etc/dconf/db/gdm", "/etc/dconf/db/gdm.d"]
        );
    }

    #[test]
    fn the_gdm_override_is_readable_by_every_user() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("gdm.d");
        create_shared_dir(&dir).unwrap();
        let file = dir.join("99-gaze");
        std::fs::write(&file, "old").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        write_shared_file(&file, GDM_DCONF_OVERRIDE_CONTENT).unwrap();
        let mode =
            |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o755);
        assert_eq!(mode(&file), 0o644);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            GDM_DCONF_OVERRIDE_CONTENT
        );
    }

    #[test]
    fn a_compiled_db_left_private_becomes_readable() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("gdm");
        std::fs::write(&db, "db").unwrap();
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o600)).unwrap();
        share_compiled_db(&db).unwrap();
        assert_eq!(
            std::fs::metadata(&db).unwrap().permissions().mode() & 0o777,
            0o644
        );
        share_compiled_db(&temp.path().join("missing")).unwrap();
    }

    #[test]
    fn a_hand_edit_blocks_saving_until_gazed_reloads() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        let path = path.to_str().unwrap();
        Config::default().save_to(path).unwrap();
        let settings =
            ConfigState::new(Config::default()).tracking_file(path, std::fs::read(path).ok());
        let file = settings.tracked_file().unwrap();
        file.ensure_unchanged().unwrap();

        let mut changed = Config::default();
        changed.liveness.enabled = !changed.liveness.enabled;
        file.save(&changed).unwrap();
        file.ensure_unchanged().unwrap();

        let mut edited = std::fs::read_to_string(path).unwrap();
        edited.push_str("\n# hand edit\n");
        std::fs::write(path, edited).unwrap();
        let error = file.ensure_unchanged().unwrap_err().to_string();
        assert!(error.contains("restart gazed"), "{error}");
    }

    #[test]
    fn a_hand_edit_made_while_a_change_is_prepared_survives_the_save() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        let path = path.to_str().unwrap();
        Config::default().save_to(path).unwrap();
        let settings =
            ConfigState::new(Config::default()).tracking_file(path, std::fs::read(path).ok());
        let file = settings.tracked_file().unwrap();
        file.ensure_unchanged().unwrap();

        let mut edited = std::fs::read_to_string(path).unwrap();
        edited.push_str("\n# hand edit\n");
        std::fs::write(path, &edited).unwrap();

        let error = settings_error(file.save(&Config::default()).unwrap_err()).to_string();
        assert!(error.contains("changed on disk"), "{error}");
        assert!(!error.contains("template storage"), "{error}");
        assert_eq!(std::fs::read_to_string(path).unwrap(), edited);
    }

    #[test]
    fn a_config_file_created_by_hand_also_blocks_saving() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        let path = path.to_str().unwrap();
        let settings = ConfigState::new(Config::default()).tracking_file(path, None);
        let file = settings.tracked_file().unwrap();
        file.ensure_unchanged().unwrap();
        Config::default().save_to(path).unwrap();
        assert!(file.ensure_unchanged().is_err());
    }

    fn assert_reloads(loaded: &Config, requested: &Config, expected: (bool, bool, bool, bool)) {
        let reload = ModelReloads::between(loaded, requested);
        assert_eq!(
            (
                reload.detector,
                reload.recognizer,
                reload.liveness,
                reload.inference
            ),
            expected
        );
    }

    #[test]
    fn ordinary_settings_updates_reuse_all_sessions() {
        let loaded = Config::default();
        let mut requested = loaded.clone();
        requested.security =
            SecurityLevel::custom("standard".into(), "standard".into(), 0.6, "and".into());
        requested.cameras.rgb = "/dev/video4".into();
        requested.cameras.emitter_enabled = !loaded.cameras.emitter_enabled;
        requested.auth.abort_if_ssh = !loaded.auth.abort_if_ssh;
        requested.enrollment.max_templates += 1;
        requested.liveness.threshold = 0.9;
        requested.liveness.max_seconds = 3.0;
        requested.storage.encrypt_templates = !loaded.storage.encrypt_templates;
        assert_reloads(&loaded, &requested, (false, false, false, false));
        assert_reloads(&loaded, &loaded, (false, false, false, false));
    }

    #[test]
    fn presets_that_resolve_to_the_same_models_reuse_sessions() {
        for (before, after) in [
            (SecurityLevel::low(), SecurityLevel::medium()),
            (SecurityLevel::high(), SecurityLevel::maximum()),
        ] {
            let loaded = Config {
                security: before,
                ..Config::default()
            };
            let mut requested = loaded.clone();
            requested.security = after;
            assert_reloads(&loaded, &requested, (false, false, false, false));
        }
    }

    #[test]
    fn changing_one_model_reloads_only_that_component() {
        let loaded = Config::default();
        for (detector, recognizer, expected) in [
            ("accurate", "standard", (true, false, false, false)),
            ("standard", "accurate", (false, true, false, false)),
            ("accurate", "accurate", (true, true, false, false)),
        ] {
            let mut requested = loaded.clone();
            requested.security =
                SecurityLevel::custom(detector.into(), recognizer.into(), 0.4, "and".into());
            assert_reloads(&loaded, &requested, expected);
        }
    }

    #[test]
    fn toggling_liveness_changes_only_its_session() {
        let enabled = Config::default();
        let mut disabled = enabled.clone();
        disabled.liveness.enabled = false;
        assert_reloads(&enabled, &disabled, (false, false, true, false));
        assert_reloads(&disabled, &enabled, (false, false, true, false));
        assert_reloads(&disabled, &disabled, (false, false, false, false));
    }

    #[test]
    fn provider_and_device_changes_reload_all_enabled_sessions() {
        let mut openvino = Config::default();
        openvino.inference.execution_provider = "openvino".into();
        for (provider, device) in [("cpu", "cpu"), ("openvino", "gpu")] {
            let mut requested = openvino.clone();
            requested.inference.execution_provider = provider.into();
            requested.inference.device = device.into();
            requested.inference.validate().unwrap();
            assert_reloads(&openvino, &requested, (true, true, true, true));
            let mut disabled = openvino.clone();
            disabled.liveness.enabled = false;
            requested.liveness.enabled = false;
            assert_reloads(&disabled, &requested, (true, true, false, true));
        }
    }

    #[tokio::test]
    async fn config_warnings_are_not_repeated_by_property_reads() {
        use std::io::{Read, Seek};

        let output = Arc::new(tempfile::tempfile().unwrap());
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(output.clone())
            .finish();
        let _subscriber = tracing::subscriber::set_default(subscriber);
        let mut config = Config::default();
        config.storage.encrypt_templates = false;
        config.storage.unlock_gnome_keyring = true;
        let settings = ConfigState::new(config);
        for _ in 0..3 {
            assert!(!settings.read().await.storage.unlock_gnome_keyring);
        }
        let mut reader = output.as_ref();
        reader.rewind().unwrap();
        let mut logs = String::new();
        reader.read_to_string(&mut logs).unwrap();
        assert_eq!(logs.matches("ignoring the keyring options").count(), 1);
    }

    #[tokio::test]
    async fn model_reloads_are_computed_from_the_applied_snapshot() {
        let settings = ConfigState::new(Config::default());
        let loaded = settings.read().await;
        let mut requested = loaded.clone();
        requested.security = SecurityLevel::high();
        assert_reloads(&loaded, &requested, (true, true, false, false));
        assert_eq!(settings.read().await.security.level, "medium");
    }

    #[test]
    fn gdm_tasks_use_stored_runtime_handle_without_current_tokio_context() {
        assert!(tokio::runtime::Handle::try_current().is_err());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let rt_handle = runtime.handle().clone();

        let enabled =
            futures::executor::block_on(run_gdm_task(&rt_handle, "read", || Ok(true))).unwrap();

        assert!(enabled);
    }

    #[test]
    fn apply_uses_stored_runtime_handle_without_current_tokio_context() {
        assert!(tokio::runtime::Handle::try_current().is_err());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let rt_handle = runtime.handle().clone();
        let settings = ConfigState::new(Config::default());
        let cancel = Arc::new(Mutex::new(None));

        futures::executor::block_on(settings.apply(
            &rt_handle,
            &cancel,
            |mut config| {
                config.liveness.threshold = 0.95;
                Ok((config, ()))
            },
            |_, ()| Ok(()),
        ))
        .unwrap();

        let current = futures::executor::block_on(settings.read());
        assert_eq!(current.liveness.threshold, 0.95);
    }

    #[tokio::test]
    async fn failed_preparation_leaves_the_capture_and_config_untouched() {
        let settings = ConfigState::new(Config::default());
        let rt_handle = tokio::runtime::Handle::current();
        let (tx, mut rx) = oneshot::channel();
        let cancel = Arc::new(Mutex::new(Some(tx)));
        let run = settings.for_run(&mut rx).await.unwrap();
        let committed = Arc::new(AtomicBool::new(false));
        let marker = committed.clone();
        let result = settings
            .apply(
                &rt_handle,
                &cancel,
                |_| Err::<(Config, ()), _>(fdo::Error::Failed("model load failed".into())),
                move |_, ()| {
                    marker.store(true, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await;
        assert!(result.is_err());
        assert!(!committed.load(Ordering::SeqCst));
        assert_eq!(rx.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        assert_eq!(run.security.level, "medium");
        assert_eq!(settings.read().await.security.level, "medium");
    }

    #[tokio::test]
    async fn updates_cancel_capture_but_wait_for_teardown_before_swapping_models() {
        let settings = Arc::new(ConfigState::new(Config::default()));
        let rt_handle = tokio::runtime::Handle::current();
        let (tx, mut rx) = oneshot::channel();
        let cancel = Arc::new(Mutex::new(Some(tx)));
        let run = settings.for_run(&mut rx).await.unwrap();
        let committed = Arc::new(AtomicBool::new(false));
        let marker = committed.clone();
        let writer = settings.clone();
        let updating = tokio::spawn(async move {
            writer
                .apply(
                    &rt_handle,
                    &cancel,
                    |mut config| {
                        config.security = SecurityLevel::high();
                        Ok((config, ()))
                    },
                    move |_, ()| {
                        marker.store(true, Ordering::SeqCst);
                        Ok(())
                    },
                )
                .await
        });
        rx.await.unwrap();
        assert!(!committed.load(Ordering::SeqCst));
        assert_eq!(run.security.level, "medium");

        let (_next_tx, mut next_rx) = oneshot::channel();
        let next_run = settings.for_run(&mut next_rx);
        tokio::pin!(next_run);
        assert!(futures::poll!(&mut next_run).is_pending());
        drop(run);
        updating.await.unwrap().unwrap();
        assert!(committed.load(Ordering::SeqCst));
        assert_eq!(next_run.await.unwrap().security.level, "high");
    }

    #[tokio::test]
    async fn a_run_waiting_for_config_can_be_cancelled() {
        let settings = ConfigState::new(Config::default());
        let writer = settings.current.write().await;
        let (tx, mut rx) = oneshot::channel();
        let run = settings.for_run(&mut rx);
        tokio::pin!(run);
        assert!(futures::poll!(&mut run).is_pending());
        tx.send(()).unwrap();
        assert!(run.await.is_err());
        drop(writer);
        assert!(settings.current.try_write().is_ok());
    }

    #[tokio::test]
    async fn concurrent_updates_build_on_the_last_successful_commit() {
        let settings = ConfigState::new(Config::default());
        let rt_handle = tokio::runtime::Handle::current();
        let cancel = Arc::new(Mutex::new(None));
        let (camera, liveness) = tokio::join!(
            settings.apply(
                &rt_handle,
                &cancel,
                |mut config| {
                    config.cameras.rgb = "/dev/video8".into();
                    Ok((config, ()))
                },
                |_, ()| Ok(()),
            ),
            settings.apply(
                &rt_handle,
                &cancel,
                |mut config| {
                    config.liveness.threshold = 0.95;
                    Ok((config, ()))
                },
                |_, ()| Ok(()),
            ),
        );
        camera.unwrap();
        liveness.unwrap();
        let current = settings.read().await;
        assert_eq!(current.cameras.rgb, "/dev/video8".into());
        assert_eq!(current.liveness.threshold, 0.95);
    }

    #[tokio::test]
    async fn blocking_preparation_keeps_the_runtime_and_old_capture_available() {
        let settings = Arc::new(ConfigState::new(Config::default()));
        let rt_handle = tokio::runtime::Handle::current();
        let (cancel_tx, mut cancel_rx) = oneshot::channel();
        let cancel = Arc::new(Mutex::new(Some(cancel_tx)));
        let run = settings.for_run(&mut cancel_rx).await.unwrap();
        let (started_tx, started_rx) = oneshot::channel();
        let (finish_tx, finish_rx) = oneshot::channel();
        let writer = settings.clone();
        let updating = tokio::spawn(async move {
            writer
                .apply(
                    &rt_handle,
                    &cancel,
                    move |mut config| {
                        started_tx.send(()).unwrap();
                        finish_rx.blocking_recv().unwrap();
                        config.liveness.threshold = 0.95;
                        Ok((config, ()))
                    },
                    |_, ()| Ok(()),
                )
                .await
        });
        started_rx.await.unwrap();
        assert_eq!(
            settings.read().await.liveness.threshold,
            run.liveness.threshold
        );
        assert_eq!(
            cancel_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
        finish_tx.send(()).unwrap();
        cancel_rx.await.unwrap();
        drop(run);
        updating.await.unwrap().unwrap();
        assert_eq!(settings.read().await.liveness.threshold, 0.95);
    }

    #[tokio::test]
    async fn cancelled_preparation_stays_serialized_until_its_worker_finishes() {
        let settings = Arc::new(ConfigState::new(Config::default()));
        let rt_handle = tokio::runtime::Handle::current();
        let cancel = Arc::new(Mutex::new(None));
        let (started_tx, started_rx) = oneshot::channel();
        let (finish_tx, finish_rx) = oneshot::channel();
        let writer = settings.clone();
        let first_cancel = cancel.clone();
        let updating = tokio::spawn(async move {
            writer
                .apply(
                    &rt_handle,
                    &first_cancel,
                    move |mut config| {
                        started_tx.send(()).unwrap();
                        finish_rx.blocking_recv().unwrap();
                        config.security = SecurityLevel::high();
                        Ok((config, ()))
                    },
                    |_, ()| panic!("an abandoned preparation must not commit"),
                )
                .await
        });
        started_rx.await.unwrap();
        updating.abort();
        assert!(updating.await.unwrap_err().is_cancelled());
        assert!(settings.updates.try_lock().is_err());
        let rt_handle = tokio::runtime::Handle::current();
        let next = settings.apply(
            &rt_handle,
            &cancel,
            |mut config| {
                config.liveness.threshold = 0.95;
                Ok((config, ()))
            },
            |_, ()| Ok(()),
        );
        tokio::pin!(next);
        assert!(futures::poll!(&mut next).is_pending());
        assert_eq!(settings.read().await.security.level, "medium");
        finish_tx.send(()).unwrap();
        next.await.unwrap();
        let current = settings.read().await;
        assert_eq!(current.security.level, "medium");
        assert_eq!(current.liveness.threshold, 0.95);
    }

    #[tokio::test]
    async fn a_blocking_commit_pins_settings_even_after_the_request_is_dropped() {
        let settings = Arc::new(ConfigState::new(Config::default()));
        let rt_handle = tokio::runtime::Handle::current();
        let cancel = Arc::new(Mutex::new(None));
        let (started_tx, started_rx) = oneshot::channel();
        let (finish_tx, finish_rx) = oneshot::channel();
        let writer = settings.clone();
        let updating = tokio::spawn(async move {
            writer
                .apply(
                    &rt_handle,
                    &cancel,
                    |mut config| {
                        config.liveness.threshold = 0.95;
                        Ok((config, ()))
                    },
                    move |_, ()| {
                        started_tx.send(()).unwrap();
                        finish_rx.blocking_recv().unwrap();
                        Ok(())
                    },
                )
                .await
        });
        started_rx.await.unwrap();
        updating.abort();
        assert!(updating.await.unwrap_err().is_cancelled());
        let read = settings.read();
        tokio::pin!(read);
        assert!(futures::poll!(&mut read).is_pending());
        tokio::time::sleep(Duration::from_millis(1)).await;
        finish_tx.send(()).unwrap();
        assert_eq!(read.await.liveness.threshold, 0.95);
    }

    #[tokio::test]
    async fn failed_persistence_keeps_the_snapshot_and_allows_a_retry() {
        let settings = ConfigState::new(Config::default());
        let rt_handle = tokio::runtime::Handle::current();
        let cancel = Arc::new(Mutex::new(None));
        let before = settings.read().await.to_toml().unwrap();
        let result = settings
            .apply(
                &rt_handle,
                &cancel,
                |mut config| {
                    config.security = SecurityLevel::high();
                    Ok((config, ()))
                },
                |_, ()| Err(fdo::Error::Failed("read-only config file".into())),
            )
            .await;
        assert!(result.is_err());
        assert_eq!(settings.read().await.to_toml().unwrap(), before);
        settings
            .apply(
                &rt_handle,
                &cancel,
                |mut config| {
                    config.security = SecurityLevel::high();
                    Ok((config, ()))
                },
                |_, ()| Ok(()),
            )
            .await
            .unwrap();
        assert_eq!(settings.read().await.security.level, "high");
    }

    #[test]
    fn switching_between_ir_only_and_rgb_toggles_liveness_reload() {
        let mut ir_only = Config::default();
        ir_only.cameras.rgb = "".into();
        ir_only.cameras.ir = "/dev/video2".into();
        let with_rgb = Config::default();
        assert_reloads(&ir_only, &with_rgb, (false, false, true, false));
        assert_reloads(&with_rgb, &ir_only, (false, false, true, false));
    }
}
