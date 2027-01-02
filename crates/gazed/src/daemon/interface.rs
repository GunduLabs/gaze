// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use super::access::reconcile_account;
use super::*;
use zbus::interface;

#[derive(Default)]
struct StepSignal {
    lock: std::sync::Mutex<()>,
    changed: std::sync::Condvar,
}

impl StepSignal {
    fn notify(&self) {
        let _guard = self.lock.lock().unwrap_or_else(|error| error.into_inner());
        self.changed.notify_all();
    }

    fn wait_while(&self, mut waiting: impl FnMut() -> bool) {
        let mut guard = self.lock.lock().unwrap_or_else(|error| error.into_inner());
        while waiting() {
            guard = match self.changed.wait_timeout(guard, Duration::from_secs(1)) {
                Ok((guard, _)) => guard,
                Err(error) => error.into_inner().0,
            };
        }
    }
}

enum EnrollMsg {
    Status(usize, Spectrum, CaptureStatus),
    Captured(usize, Spectrum, Array1<f32>),
    Error(String),
}

/// Restrict KWallet unlock to KDE greeter PAM services.
fn is_kwallet_pam_service(pam_service: &str) -> bool {
    matches!(
        pam_service,
        "sddm" | "plasmalogin" | "plasmalogin-fingerprint"
    )
}

#[interface(name = "com.gundulabs.Gaze")]
impl AuthDaemon {
    async fn authorize_enrollment(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<()> {
        Self::ensure_authorized(&header, POLKIT_ACTION_MANAGE_FACES).await
    }

    async fn authorize_settings(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<()> {
        Self::ensure_authorized(&header, POLKIT_ACTION_MANAGE_CONFIG).await
    }

    async fn register_extension(
        &self,
        #[zbus(header)] header: Header<'_>,
        active: bool,
    ) -> fdo::Result<()> {
        let uid = Self::pam_internal_write_owner(&header).await?;
        if extension_status_is_news(uid, active, Instant::now()) {
            info!(uid, active, "Registered extension status");
        }
        Ok(())
    }

    async fn claim(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
        username: String,
    ) -> fdo::Result<()> {
        let sender = header
            .sender()
            .map(|s| s.to_string())
            .ok_or_else(|| fdo::Error::AccessDenied("Missing DBus sender".into()))?;

        let caller_uid = Self::caller_uid(&header).await?;
        let target_uid = Self::username_uid(&username)?;
        if caller_uid != 0 && caller_uid != target_uid {
            Self::ensure_authorized(&header, POLKIT_ACTION_MANAGE_FACES).await?;
        }

        if !Self::seat_camera_available(caller_uid, target_uid).await {
            return Err(fdo::Error::AccessDenied(
                "refusing face authentication: the seat camera belongs to another user's session"
                    .into(),
            ));
        }
        self.reconcile_template_owner(&username, target_uid).await?;

        let mut state = self.claim_state.lock().await;
        if let Some(existing) = &*state {
            if existing.sender == sender {
                if existing.username == username {
                    return Ok(());
                }
                return Err(fdo::Error::Failed(format!(
                    "Device already claimed for '{}'; release it before claiming for another user",
                    existing.username
                )));
            }
            if caller_uid == 0 {
                self.cancel_active_tasks().await;
                info!(
                    sender = %sender,
                    previous_sender = %existing.sender,
                    "Root caller preempting existing daemon claim"
                );
            } else {
                return Err(fdo::Error::Failed(
                    "Device already claimed by another interface".into(),
                ));
            }
        }

        info!(
            sender = %sender,
            username = %username,
            target_uid,
            caller_uid,
            "Claimed daemon"
        );
        let epoch = CLAIM_EPOCH.fetch_add(1, Ordering::Relaxed);

        let claim_state = self.claim_state.clone();
        let active_cancel = self.active_cancel.clone();
        let timeout_sender = sender.clone();
        let timeout = self.rt_handle.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(CLAIM_TIMEOUT_SECS)).await;
            if release_claim_epoch(&claim_state, &active_cancel, epoch).await {
                warn!(
                    sender = %timeout_sender,
                    timeout_secs = CLAIM_TIMEOUT_SECS,
                    "Claim timed out and was reclaimed; the client never released it"
                );
            }
        });

        *state = Some(ClaimState {
            username,
            sender: sender.clone(),
            epoch,
            _timeout: Some(Arc::new(ClaimTimeout(timeout.abort_handle()))),
        });
        drop(state);

        let claim_state = self.claim_state.clone();
        let active_cancel = self.active_cancel.clone();
        let conn = conn.clone();
        let sender_for_check = sender.clone();

        // The watcher may have handled this sender's disappearance while the claim was still
        // being authorized, finding nothing to release, so confirm the owner once here.
        self.rt_handle.spawn(async move {
            let dbus = match fdo::DBusProxy::new(&conn).await {
                Ok(dbus) => dbus,
                Err(e) => {
                    warn!(
                        sender = %sender_for_check,
                        error = %e,
                        "No DBus proxy to confirm the claim owner; this claim will hold \
                         until it times out"
                    );
                    return;
                }
            };

            let watched = match BusName::try_from(sender_for_check.clone()) {
                Ok(watched) => watched,
                Err(e) => {
                    warn!(
                        sender = %sender_for_check,
                        error = %e,
                        "Unparsable claim sender; skipping the owner confirmation"
                    );
                    return;
                }
            };

            match dbus.name_has_owner(watched).await {
                Ok(false) => {
                    if release_claim_epoch(&claim_state, &active_cancel, epoch).await {
                        info!(
                            sender = %sender_for_check,
                            "Sender vanished while claiming, auto-releasing claim"
                        );
                    }
                }
                Ok(true) => {}
                Err(e) => warn!(
                    sender = %sender_for_check,
                    error = %e,
                    "Could not confirm the claim owner; a sender that vanished while \
                     claiming will hold the claim until it times out"
                ),
            }
        });

        Ok(())
    }

    async fn release(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<()> {
        let sender = header
            .sender()
            .map(|s| s.to_string())
            .ok_or_else(|| fdo::Error::AccessDenied("Missing DBus sender".into()))?;

        let mut state = self.claim_state.lock().await;
        if let Some(claim) = &*state {
            if claim.sender != sender {
                return Err(fdo::Error::Failed("Sender does not own the claim".into()));
            }

            self.cancel_active_tasks().await;
            *state = None;
            info!(sender = %sender, "Released daemon");
            Ok(())
        } else {
            Err(fdo::Error::Failed("Daemon not claimed".into()))
        }
    }

    async fn verify_start(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        #[zbus(header)] header: Header<'_>,
        _face_name: String,
    ) -> fdo::Result<()> {
        self.start_verification(ctxt, header, None, false).await
    }

    async fn verify_start_for(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        #[zbus(header)] header: Header<'_>,
        _face_name: String,
        pam_service: String,
    ) -> fdo::Result<()> {
        self.start_verification(ctxt, header, Some(pam_service), false)
            .await
    }

    async fn verify_start_for_keyring(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<()> {
        self.start_verification(ctxt, header, Some("gdm-face".into()), true)
            .await
    }

    async fn verify_start_for_kwallet(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        #[zbus(header)] header: Header<'_>,
        pam_service: String,
    ) -> fdo::Result<()> {
        if !is_kwallet_pam_service(pam_service.as_str()) {
            return Err(fdo::Error::InvalidArgs(
                "KWallet requires a KDE login service".into(),
            ));
        }
        self.start_verification(ctxt, header, Some(pam_service), true)
            .await
    }

    async fn kwallet_enabled(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<bool> {
        Self::ensure_config_read_access(&header).await?;
        Ok(self.current_config().await.storage.unlock_kwallet)
    }

    async fn keyring_enabled(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<bool> {
        Self::ensure_config_read_access(&header).await?;
        Ok(self.current_config().await.storage.unlock_gnome_keyring)
    }

    async fn ir_frame_size(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<(u32, u32)> {
        Self::ensure_config_read_access(&header).await?;
        Ok(self
            .current_config()
            .await
            .cameras
            .ir_frame_size()
            .unwrap_or((0, 0)))
    }

    async fn config_toml(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<String> {
        Self::ensure_config_read_access(&header).await?;
        let mut config = self.current_config().await;
        config.security = config.security.effective();
        config
            .to_toml()
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn verify_timeout_ms(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<u32> {
        Self::ensure_config_read_access(&header).await?;
        let config = self.current_config().await;
        Ok(gaze_core::dbus::verify_client_timeout(&config).as_millis() as u32)
    }

    async fn set_ir_frame_size(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        #[zbus(header)] header: Header<'_>,
        width: u32,
        height: u32,
    ) -> fdo::Result<()> {
        Self::ensure_authorized(&header, POLKIT_ACTION_MANAGE_CONFIG).await?;
        let requested = ((width, height) != (0, 0)).then_some((width, height));
        if self.current_config().await.cameras.ir_frame_size() == requested {
            return Ok(());
        }
        self.apply_config(move |mut config| {
            config.cameras.set_ir_frame_size(requested);
            Ok(config)
        })
        .await?;
        self.config_invalidate(&ctxt).await.map_err(Into::into)
    }

    async fn verify_stop(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<()> {
        let claim = self.check_claim(&header).await?;
        cancel_claim_task(&self.claim_state, &self.active_cancel, claim.epoch).await
    }

    async fn enroll_start(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        #[zbus(header)] header: Header<'_>,
        face_name: String,
    ) -> fdo::Result<()> {
        self.enroll_start_on(ctxt, header, face_name, 0).await
    }

    async fn enroll_start_on(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        #[zbus(header)] header: Header<'_>,
        face_name: String,
        camera_system: u32,
    ) -> fdo::Result<()> {
        let claim = self.check_claim(&header).await?;
        let username = claim.username.clone();
        Self::ensure_face_write_access(&header, &username, POLKIT_ACTION_MANAGE_FACES).await?;
        let signal_destination = Self::signal_destination(&claim.sender)?;

        if self.db.lock().await.has_face(&username, &face_name) {
            UserDatabase::validate_face_name(&face_name)
        } else {
            UserDatabase::validate_new_face_name(&face_name)
        }
        .map_err(Self::map_user_db_error)?;

        let db_arc = self.db.clone();
        let duress_lockout = self.duress_lockout.clone();

        let (caller_uid, target_uid) = Self::ensure_claim_camera_access(&header, &claim).await?;
        let mut rx =
            replace_claim_task(&self.claim_state, &self.active_cancel, claim.epoch).await?;
        let config = self.settings.for_run(&mut rx).await?;
        let sessions = self.capture_models(&config)?;
        let rgb_models = sessions.rgb;
        let ir_models = sessions.ir;
        let Some(cameras) = config
            .cameras
            .systems()
            .into_iter()
            .nth(camera_system as usize)
        else {
            return Err(fdo::Error::InvalidArgs(format!(
                "camera system {camera_system} is not configured"
            )));
        };
        let sources = resolve_configured_sources(&cameras);
        let rgb_device = sources.rgb;
        let ir_device = sources.ir;
        let ir_node = sources.ir_node;
        let emitter_enabled = cameras.emitter_enabled;
        let mut system_config: Config = (*config).clone();
        system_config.cameras = cameras;
        let conn = ctxt.connection().clone();
        let path = ctxt.path().to_owned();
        let claim_state = self.claim_state.clone();
        let camera_lease = self.camera_lease.clone();
        let warm_ir = self.warm_ir.clone();

        self.rt_handle.spawn(async move {
            let ctxt = match SignalEmitter::new(&conn, path) {
                Ok(emitter) => emitter.set_destination(signal_destination),
                Err(e) => {
                    error!("Failed to create signal emitter: {e}");
                    return;
                }
            };

            let run_rgb = !rgb_device.is_empty();
            let mut run_ir = !ir_device.is_empty();
            if run_ir && rgb_continues_without_ir(config.security.hybrid_policy(), run_rgb) {
                let source = ir_device.clone();
                let disconnected = tokio::task::spawn_blocking(move || {
                    gaze_vision::camera::camera_disconnected(&source, false, false)
                })
                .await
                .unwrap_or(false);
                if disconnected {
                    warn!("EnrollStart: IR camera {ir_device:?} is not connected; enrolling RGB only");
                    run_ir = false;
                }
            }

            let prompts = [
                EnrollPrompt::LookStraight,
                EnrollPrompt::LookUp,
                EnrollPrompt::LookDown,
                EnrollPrompt::LookLeft,
                EnrollPrompt::LookRight,
            ];
            let max_steps = prompts.len() as u32;

            if !run_rgb && !run_ir {
                error!("No cameras configured for enrollment");
                let _ = Self::enroll_status(&ctxt, &face_name, 0, max_steps, true, EnrollPrompt::CameraFailed, -1.0).await;
                return;
            }

            let _camera_lease_guard = match acquire_camera_lease(
                &camera_lease,
                &mut rx,
                None,
                Self::seat_camera_available(caller_uid, target_uid),
            ).await {
                Ok(guard) => guard,
                Err(reason) => {
                    info!(?reason, "EnrollStart: camera lease refused");
                    let _ = Self::enroll_status(&ctxt, &face_name, 0, max_steps, true, EnrollPrompt::Cancelled, -1.0).await;
                    return;
                }
            };
            if rx.try_recv() != Err(oneshot::error::TryRecvError::Empty) {
                let _ = Self::enroll_status(&ctxt, &face_name, 0, max_steps, true, EnrollPrompt::Cancelled, -1.0).await;
                return;
            }
            clear_warm_ir(&warm_ir);

            info!(
                "EnrollStart: capturing faces for {}, target: {}, run_rgb: {}, run_ir: {}",
                username, face_name, run_rgb, run_ir
            );

            let orientation_watch = OrientationWatch::start(config.cameras.auto_rotate).await;
            let orientation = orientation_watch.as_ref().map(OrientationWatch::handle);


            let (enroll_tx, mut enroll_rx) = tokio::sync::mpsc::channel::<EnrollMsg>(10);
            let (preview_tx, mut preview_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(1);
            let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let completed_steps_atomic = Arc::new(std::sync::atomic::AtomicU32::new(0));
            let rgb_captured_for_step = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let step_signal = Arc::new(StepSignal::default());

            let mut rgb_thread = None;
            if let Some(rgb_models) = rgb_models.filter(|_| run_rgb) {
                let detector_arc = rgb_models.detector;
                let recognizer_rgb_arc = rgb_models.recognizer;
                let stop_clone = stop_flag.clone();
                let tx = enroll_tx.clone();
                let detector_arc = detector_arc.clone();
                let config_clone = system_config.clone();
                let recognizer_rgb_arc = recognizer_rgb_arc.clone();
                let completed_steps_clone = completed_steps_atomic.clone();
                let rgb_device_clone = rgb_device.clone();
                let rgb_captured_for_step_clone = rgb_captured_for_step.clone();
                let step_signal_clone = step_signal.clone();
                let preview_tx_clone = preview_tx.clone();
                let orientation_clone = orientation.clone();

                rgb_thread = Some(std::thread::spawn(move || {
                    let mut checker = FaceChecker::new(detector_arc, &config_clone, Spectrum::Rgb, true)
                        .with_orientation(orientation_clone);
                    let mut preview = PreviewStream::new(preview_tx_clone);
                    let mut pose_baseline = None;

                    // Cameras like the Logitech Brio 4K cannot stream RGB and IR at once, so
                    // dual-spectrum mode releases the RGB camera once a step is captured.
                    if run_ir {
                        let mut dead_streams = 0u32;

                        'steps: loop {
                            if stop_clone.load(std::sync::atomic::Ordering::Relaxed) {
                                return;
                            }
                            let step = completed_steps_clone.load(std::sync::atomic::Ordering::Relaxed) as usize;
                            if step >= max_steps as usize {
                                return;
                            }
                            if rgb_captured_for_step_clone.load(std::sync::atomic::Ordering::Relaxed) {
                                step_signal_clone.wait_while(|| {
                                    !stop_clone.load(std::sync::atomic::Ordering::Relaxed)
                                        && rgb_captured_for_step_clone.load(std::sync::atomic::Ordering::Relaxed)
                                });
                                continue;
                            }

                            let mut cam = match Camera::open_rgb_privileged(
                                &rgb_device_clone,
                                config_clone.cameras.nonphysical_rgb_opt_in(),
                            ) {
                                Ok(c) => c,
                                Err(e) => {
                                    dead_streams += 1;
                                    if dead_streams >= 3 {
                                        let _ = tx.blocking_send(EnrollMsg::Error(format!("RGB Camera open error: {e}")));
                                        return;
                                    }
                                    std::thread::sleep(Duration::from_millis(200));
                                    continue;
                                }
                            };
                            let mut pose_stability = EnrollmentPoseStability::default();

                            while let Some(frame) = cam.next_interruptible(&stop_clone) {
                                if stop_clone.load(std::sync::atomic::Ordering::Relaxed) {
                                    return;
                                }
                                let current_step = completed_steps_clone.load(std::sync::atomic::Ordering::Relaxed) as usize;
                                if current_step >= max_steps as usize {
                                    return;
                                }
                                if current_step != step {
                                    continue 'steps;
                                }

                                let frame = checker.orient(frame);
                                preview.offer(&frame);

                                let prompt = prompts[current_step];

                                let (status, result_opt) = {
                                    let mut recognizer = recognizer_rgb_arc.blocking_lock();
                                    match process_frame_sync(&mut checker, &mut recognizer, &frame, false) {
                                        Ok(res) => res,
                                        Err(error) => {
                                            let message = format!("RGB inference failed: {error:#}");
                                            error!("{message}");
                                            let _ = tx.blocking_send(EnrollMsg::Error(message));
                                            return;
                                        }
                                    }
                                };

                                let _ = tx.try_send(EnrollMsg::Status(current_step, Spectrum::Rgb, status));

                                if status == CaptureStatus::Usable && let Some(data) = result_opt {
                                    let is_stable = pose_stability.update(prompt, data.yaw, data.pitch);
                                    let pose_matches = enrollment_pose_matches(
                                        prompt,
                                        data.yaw,
                                        data.pitch,
                                        pose_baseline,
                                    );

                                    if is_stable && pose_matches {
                                        if prompt == EnrollPrompt::LookStraight {
                                            pose_baseline = Some((data.yaw, data.pitch));
                                        }
                                        // The flag hands the device to the IR thread, so it must be closed first.
                                        drop(cam);
                                        rgb_captured_for_step_clone.store(true, std::sync::atomic::Ordering::Relaxed);
                                        step_signal_clone.notify();
                                        let _ = tx.blocking_send(EnrollMsg::Captured(current_step, Spectrum::Rgb, data.embedding));
                                        dead_streams = 0;
                                        continue 'steps;
                                    }
                                } else {
                                    pose_stability.reset();
                                }
                            }

                            dead_streams += 1;
                            if dead_streams >= 3 {
                                let _ = tx.blocking_send(EnrollMsg::Error(
                                    "RGB camera stream stopped unexpectedly".into(),
                                ));
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(200));
                        }
                    }

                    let mut cam = match Camera::open_rgb_privileged(
                        &rgb_device_clone,
                        config_clone.cameras.nonphysical_rgb_opt_in(),
                    ) {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = tx.blocking_send(EnrollMsg::Error(format!("RGB Camera open error: {e}")));
                            return;
                        }
                    };

                    let mut last_processed_step = usize::MAX;
                    let mut captured_for_step = false;
                    let mut pose_stability = EnrollmentPoseStability::default();

                    while let Some(frame) = cam.next_interruptible(&stop_clone) {
                        if stop_clone.load(std::sync::atomic::Ordering::Relaxed) {
                            break;
                        }
                        let current_step = completed_steps_clone.load(std::sync::atomic::Ordering::Relaxed) as usize;
                        if current_step >= max_steps as usize {
                            break;
                        }

                        if current_step != last_processed_step {
                            last_processed_step = current_step;
                            captured_for_step = false;
                            pose_stability.reset();
                        }

                        if captured_for_step {
                            std::thread::sleep(Duration::from_millis(100));
                            continue;
                        }

                        let frame = checker.orient(frame);
                        preview.offer(&frame);

                        let prompt = prompts[current_step];

                        let (status, result_opt) = {
                            let mut recognizer = recognizer_rgb_arc.blocking_lock();
                            match process_frame_sync(&mut checker, &mut recognizer, &frame, false) {
                                Ok(res) => res,
                                Err(error) => {
                                    let message = format!("RGB inference failed: {error:#}");
                                    error!("{message}");
                                    let _ = tx.blocking_send(EnrollMsg::Error(message));
                                    return;
                                }
                            }
                        };

                        let _ = tx.try_send(EnrollMsg::Status(current_step, Spectrum::Rgb, status));

                        if status == CaptureStatus::Usable && let Some(data) = result_opt {
                            let is_stable = pose_stability.update(prompt, data.yaw, data.pitch);
                            let pose_matches = enrollment_pose_matches(
                                prompt,
                                data.yaw,
                                data.pitch,
                                pose_baseline,
                            );

                            if is_stable && pose_matches {
                                if prompt == EnrollPrompt::LookStraight {
                                    pose_baseline = Some((data.yaw, data.pitch));
                                }
                                let _ = tx.blocking_send(EnrollMsg::Captured(current_step, Spectrum::Rgb, data.embedding));
                                captured_for_step = true;
                            }
                        } else {
                            pose_stability.reset();
                        }
                    }

                    if !stop_clone.load(std::sync::atomic::Ordering::Relaxed)
                        && completed_steps_clone.load(std::sync::atomic::Ordering::Relaxed) < max_steps
                    {
                        let _ = tx.blocking_send(EnrollMsg::Error(
                            "RGB camera stream stopped unexpectedly".into(),
                        ));
                    }
                }));
            }

            let mut ir_thread = None;
            if let Some(ir_models) = ir_models.filter(|_| run_ir) {
                let stop_clone = stop_flag.clone();
                let tx = enroll_tx.clone();
                let detector_arc = ir_models.detector;
                let config_clone = system_config.clone();
                let recognizer_ir_arc = ir_models.recognizer;
                let completed_steps_clone = completed_steps_atomic.clone();
                let ir_device_clone = ir_device.clone();
                let ir_node_clone = ir_node.clone();
                let rgb_captured_for_step_clone = rgb_captured_for_step.clone();
                let step_signal_clone = step_signal.clone();
                let preview_tx_clone = preview_tx.clone();
                let orientation_clone = orientation.clone();

                ir_thread = Some(std::thread::spawn(move || {
                    let mut checker = FaceChecker::new(detector_arc, &config_clone, Spectrum::Ir, true)
                        .with_orientation(orientation_clone);
                    let mut dark_gate = IrDarkFrameGate::new(config_clone.cameras.dark_luma_threshold);
                    let mut preview = PreviewStream::new(preview_tx_clone);

                    // Dual-spectrum mode waits for RGB to capture and release the camera, then
                    // holds IR just long enough for one lit frame; RGB already checked the pose.
                    if run_rgb {
                        let mut captured_step = usize::MAX;
                        let mut dead_streams = 0u32;

                        'steps: loop {
                            if stop_clone.load(std::sync::atomic::Ordering::Relaxed) {
                                return;
                            }
                            let step = completed_steps_clone.load(std::sync::atomic::Ordering::Relaxed) as usize;
                            if step >= max_steps as usize {
                                return;
                            }
                            if step == captured_step
                                || !rgb_captured_for_step_clone.load(std::sync::atomic::Ordering::Relaxed)
                            {
                                step_signal_clone.wait_while(|| {
                                    !stop_clone.load(std::sync::atomic::Ordering::Relaxed)
                                        && completed_steps_clone.load(std::sync::atomic::Ordering::Relaxed) as usize == step
                                        && (step == captured_step
                                            || !rgb_captured_for_step_clone.load(std::sync::atomic::Ordering::Relaxed))
                                });
                                continue;
                            }

                            // Realtek switches mode before the exact IR stream format is
                            // negotiated; changing format afterwards silently restores RGB.
                            let mut emitter = EmitterGuard::engage(
                                &CameraKind::Ir { source: ir_device_clone.clone(), node: ir_node_clone.clone() },
                                emitter_enabled
                            );
                            let mut cam = match Camera::open_ir_privileged(
                                &ir_device_clone,
                                config_clone.cameras.ir_frame_size(),
                                config_clone.cameras.ir_bridge_source(),
                            ) {
                                Ok(c) => c,
                                Err(e) => {
                                    dead_streams += 1;
                                    if dead_streams >= 3 {
                                        let _ = tx.blocking_send(EnrollMsg::Error(format!("IR Camera open error: {e}")));
                                        return;
                                    }
                                    std::thread::sleep(Duration::from_millis(200));
                                    continue;
                                }
                            };
                            let mut exposure = IrExposureGate::default();

                            while let Some(frame) = cam.next_interruptible(&stop_clone) {
                                if stop_clone.load(std::sync::atomic::Ordering::Relaxed) {
                                    return;
                                }
                                emitter.stream_started();
                                let current_step = completed_steps_clone.load(std::sync::atomic::Ordering::Relaxed) as usize;
                                if current_step >= max_steps as usize {
                                    return;
                                }
                                if current_step != step {
                                    continue 'steps;
                                }

                                let (frame_kind, luma) = dark_gate.classify_with_luma(&frame);
                                match frame_kind {
                                    IrFrameKind::Lit => {}
                                    IrFrameKind::StrobeDark => continue,
                                    IrFrameKind::EmitterDark => {
                                        let _ = tx.try_send(EnrollMsg::Status(current_step, Spectrum::Ir, CaptureStatus::TooDark));
                                        continue;
                                    }
                                }

                                let frame = checker.orient(frame);
                                preview.offer(&frame);

                                if !exposure.settled(luma) {
                                    let _ = tx.try_send(EnrollMsg::Status(current_step, Spectrum::Ir, CaptureStatus::Ready));
                                    continue;
                                }

                                let (status, result_opt) = {
                                    let mut recognizer = recognizer_ir_arc.blocking_lock();
                                    match process_frame_sync(&mut checker, &mut recognizer, &frame, false) {
                                        Ok(res) => res,
                                        Err(error) => {
                                            let message = format!("IR inference failed: {error:#}");
                                            error!("{message}");
                                            let _ = tx.blocking_send(EnrollMsg::Error(message));
                                            return;
                                        }
                                    }
                                };

                                let _ = tx.try_send(EnrollMsg::Status(current_step, Spectrum::Ir, status));

                                if status == CaptureStatus::Usable && let Some(data) = result_opt {
                                    let _ = tx.blocking_send(EnrollMsg::Captured(current_step, Spectrum::Ir, data.embedding));
                                    captured_step = step;
                                    dead_streams = 0;
                                    continue 'steps;
                                }
                            }

                            dead_streams += 1;
                            if dead_streams >= 3 {
                                let _ = tx.blocking_send(EnrollMsg::Error(
                                    "IR camera stream stopped unexpectedly".into(),
                                ));
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(200));
                        }
                    }

                    let mut emitter = EmitterGuard::engage(
                        &CameraKind::Ir { source: ir_device_clone.clone(), node: ir_node_clone.clone() },
                        emitter_enabled
                    );

                    let mut cam = match Camera::open_ir_privileged(
                        &ir_device_clone,
                        config_clone.cameras.ir_frame_size(),
                        config_clone.cameras.ir_bridge_source(),
                    ) {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = tx.blocking_send(EnrollMsg::Error(format!("IR Camera open error: {e}")));
                            return;
                        }
                    };

                    let mut exposure = IrExposureGate::default();
                    let mut last_processed_step = usize::MAX;
                    let mut captured_for_step = false;
                    let mut pose_stability = EnrollmentPoseStability::default();
                    let mut pose_baseline = None;

                    while let Some(frame) = cam.next_interruptible(&stop_clone) {
                        if stop_clone.load(std::sync::atomic::Ordering::Relaxed) {
                            break;
                        }
                        emitter.stream_started();
                        let current_step = completed_steps_clone.load(std::sync::atomic::Ordering::Relaxed) as usize;
                        if current_step >= max_steps as usize {
                            break;
                        }

                        if current_step != last_processed_step {
                            last_processed_step = current_step;
                            captured_for_step = false;
                            pose_stability.reset();
                        }

                        if captured_for_step {
                            std::thread::sleep(Duration::from_millis(100));
                            continue;
                        }

                        let (frame_kind, luma) = dark_gate.classify_with_luma(&frame);
                        match frame_kind {
                            IrFrameKind::Lit => {}
                            IrFrameKind::StrobeDark => continue,
                            IrFrameKind::EmitterDark => {
                                let _ = tx.try_send(EnrollMsg::Status(current_step, Spectrum::Ir, CaptureStatus::TooDark));
                                continue;
                            }
                        }

                        let frame = checker.orient(frame);
                        preview.offer(&frame);

                        if !exposure.settled(luma) {
                            let _ = tx.try_send(EnrollMsg::Status(current_step, Spectrum::Ir, CaptureStatus::Ready));
                            continue;
                        }

                        let prompt = prompts[current_step];

                        let (status, result_opt) = {
                            let mut recognizer = recognizer_ir_arc.blocking_lock();
                            match process_frame_sync(&mut checker, &mut recognizer, &frame, false) {
                                Ok(res) => res,
                                Err(error) => {
                                    let message = format!("IR inference failed: {error:#}");
                                    error!("{message}");
                                    let _ = tx.blocking_send(EnrollMsg::Error(message));
                                    return;
                                }
                            }
                        };

                        let _ = tx.try_send(EnrollMsg::Status(current_step, Spectrum::Ir, status));

                        if status == CaptureStatus::Usable && let Some(data) = result_opt {
                            let is_stable = pose_stability.update(prompt, data.yaw, data.pitch);
                            let pose_matches = enrollment_pose_matches(
                                prompt,
                                data.yaw,
                                data.pitch,
                                pose_baseline,
                            );

                            if is_stable && pose_matches {
                                if prompt == EnrollPrompt::LookStraight {
                                    pose_baseline = Some((data.yaw, data.pitch));
                                }
                                let _ = tx.blocking_send(EnrollMsg::Captured(current_step, Spectrum::Ir, data.embedding));
                                captured_for_step = true;
                            }
                        } else {
                            pose_stability.reset();
                        }
                    }

                    if !stop_clone.load(std::sync::atomic::Ordering::Relaxed)
                        && completed_steps_clone.load(std::sync::atomic::Ordering::Relaxed) < max_steps
                    {
                        let _ = tx.blocking_send(EnrollMsg::Error(
                            "IR camera stream stopped unexpectedly".into(),
                        ));
                    }
                }));
            }

            drop(enroll_tx);
            drop(preview_tx);

            let mut completed_steps = 0;
            let mut has_rgb_for_step = false;
            let mut has_ir_for_step = false;
            let mut step_rgb_embed = None;
            let mut step_ir_embed = None;
            let mut captured_embeddings = Vec::new();

            let mut rgb_status = CaptureStatus::NoFace;
            let mut ir_status = CaptureStatus::NoFace;
            let mut last_emitted_status = None;

            let mut last_sent_prompt = None;
            let mut aborted = false;
            let mut hold_until: Option<tokio::time::Instant> = None;

            while completed_steps < max_steps as usize || hold_until.is_some() {
                if hold_until.is_none() {
                    let prompt = prompts[completed_steps];
                    if last_sent_prompt != Some(prompt) {
                        let _ = Self::enroll_status(&ctxt, &face_name, completed_steps as u32, max_steps, false, prompt, 0.0).await;
                        last_sent_prompt = Some(prompt);
                    }
                }

                tokio::select! {
                    biased;
                    _ = &mut rx => {
                        info!("EnrollStart: cancelled");
                        let _ = Self::enroll_status(&ctxt, &face_name, completed_steps as u32, max_steps, true, EnrollPrompt::Cancelled, -1.0).await;
                        aborted = true;
                        break;
                    }
                    Some(jpeg) = preview_rx.recv() => {
                        let _ = Self::preview_frame(&ctxt, &jpeg).await;
                    }
                    _ = tokio::time::sleep_until(hold_until.unwrap_or_else(tokio::time::Instant::now)), if hold_until.is_some() => {
                        hold_until = None;
                    }
                    msg_opt = enroll_rx.recv(), if hold_until.is_none() => {
                        let Some(msg) = msg_opt else {
                            warn!("EnrollStart: all capture threads exited before enrollment finished");
                            let _ = Self::enroll_status(&ctxt, &face_name, completed_steps as u32, max_steps, true, EnrollPrompt::CameraFailed, -1.0).await;
                            aborted = true;
                            break;
                        };
                        match msg {
                            EnrollMsg::Status(step, spectrum, status) => {
                                if step != completed_steps {
                                    continue;
                                }
                                match spectrum {
                                    Spectrum::Rgb => rgb_status = status,
                                    Spectrum::Ir => ir_status = status,
                                }
                                let r_status = if has_rgb_for_step { CaptureStatus::NoFace } else { rgb_status };
                                let i_status = if has_ir_for_step { CaptureStatus::NoFace } else { ir_status };

                                Self::emit_effective_face_status(
                                    &ctxt,
                                    &mut last_emitted_status,
                                    r_status,
                                    i_status,
                                ).await;
                            }
                            EnrollMsg::Captured(step, spectrum, embed) => {
                                if step != completed_steps {
                                    continue;
                                }
                                match spectrum {
                                    Spectrum::Rgb => {
                                        has_rgb_for_step = true;
                                        step_rgb_embed = Some(embed);
                                    }
                                    Spectrum::Ir => {
                                        has_ir_for_step = true;
                                        step_ir_embed = Some(embed);
                                    }
                                }

                                let r_status = if has_rgb_for_step { CaptureStatus::NoFace } else { rgb_status };
                                let i_status = if has_ir_for_step { CaptureStatus::NoFace } else { ir_status };

                                Self::emit_effective_face_status(
                                    &ctxt,
                                    &mut last_emitted_status,
                                    r_status,
                                    i_status,
                                ).await;

                                let step_done = match (run_rgb, run_ir) {
                                    (true, true) => has_rgb_for_step && has_ir_for_step,
                                    (true, false) => has_rgb_for_step,
                                    (false, true) => has_ir_for_step,
                                    (false, false) => false,
                                };

                                if step_done {
                                    if let Some(emb) = step_rgb_embed.take() {
                                        captured_embeddings.push((emb, Spectrum::Rgb));
                                    }
                                    if let Some(emb) = step_ir_embed.take() {
                                        captured_embeddings.push((emb, Spectrum::Ir));
                                    }

                                     has_rgb_for_step = false;
                                     has_ir_for_step = false;
                                     rgb_captured_for_step.store(false, std::sync::atomic::Ordering::Relaxed);

                                    completed_steps += 1;
                                    completed_steps_atomic.store(completed_steps as u32, std::sync::atomic::Ordering::Relaxed);
                                    step_signal.notify();

                                    let _ = Self::enroll_status(&ctxt, &face_name, completed_steps as u32, max_steps, false, EnrollPrompt::Captured, 0.0).await;
                                    hold_until = Some(tokio::time::Instant::now() + Duration::from_millis(500));
                                }
                            }
                            EnrollMsg::Error(e) => {
                                error!("Enrollment error: {e}");
                                let _ = Self::enroll_status(&ctxt, &face_name, completed_steps as u32, max_steps, true, EnrollPrompt::CameraFailed, -1.0).await;
                                aborted = true;
                                break;
                            }
                        }
                    }
                }
            }

            stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
            step_signal.notify();
            // Unblock any producer waiting on a full channel before joining it.
            drop(enroll_rx);
            drop(preview_rx);
            let state = claim_state.lock().await;
            if !aborted && claim_has_epoch(&state, claim.epoch) {
                let mut db = db_arc.lock().await;
                // Stop/replacement may arrive between the loop exiting and this lock.
                let saved = if rx.try_recv() == Err(oneshot::error::TryRecvError::Empty) {
                    let now_secs = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    Some(db.next_template_id(&username, &face_name, now_secs).and_then(|template_id| {
                        db.add_template(&username, &face_name, &template_id, captured_embeddings)
                    }).and_then(|_| reconcile_account(&mut db, &duress_lockout, &username, target_uid, &LocalAccounts::read())))
                } else {
                    None
                };
                match saved {
                    Some(Ok(_)) => {
                        info!("Template saved successfully!");
                        let _ = Self::enroll_status(&ctxt, &face_name, max_steps, max_steps, true, EnrollPrompt::Completed, 0.0).await;
                    }
                    Some(Err(e)) => {
                        error!("DB error saving template: {}", e);
                        let _ = Self::enroll_status(&ctxt, &face_name, max_steps, max_steps, true, EnrollPrompt::DbFailed, -1.0).await;
                    }
                    None => {
                        let _ = Self::enroll_status(&ctxt, &face_name, completed_steps as u32, max_steps, true, EnrollPrompt::Cancelled, -1.0).await;
                    }
                }
            } else if !aborted {
                // The claim was revoked while enrollment ran, so the client still needs a final status.
                let _ = Self::enroll_status(&ctxt, &face_name, completed_steps as u32, max_steps, true, EnrollPrompt::Cancelled, -1.0).await;
            }
            drop(state);

            let _ = tokio::task::spawn_blocking(move || {
                if let Some(t) = rgb_thread {
                    let _ = t.join();
                }
                if let Some(t) = ir_thread {
                    let _ = t.join();
                }
            })
            .await;
            drop(config);
        });

        Ok(())
    }

    async fn enroll_stop(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<()> {
        let claim = self.check_claim(&header).await?;
        cancel_claim_task(&self.claim_state, &self.active_cancel, claim.epoch).await
    }

    async fn list_faces(
        &self,
        #[zbus(header)] header: Header<'_>,
        username: String,
    ) -> fdo::Result<Vec<(String, u32, bool, bool)>> {
        Self::ensure_user_access(&header, &username, POLKIT_ACTION_MANAGE_FACES).await?;
        self.reconcile_template_owner(&username, Self::username_uid(&username)?)
            .await?;
        let db = self.db.lock().await;
        db.list_faces(&username).map_err(Self::map_user_db_error)
    }

    async fn stale_faces(
        &self,
        #[zbus(header)] header: Header<'_>,
        username: String,
    ) -> fdo::Result<Vec<String>> {
        Self::ensure_user_access(&header, &username, POLKIT_ACTION_MANAGE_FACES).await?;
        self.reconcile_template_owner(&username, Self::username_uid(&username)?)
            .await?;
        let db = self.db.lock().await;
        db.stale_faces(&username).map_err(Self::map_user_db_error)
    }

    async fn improvable_faces(
        &self,
        #[zbus(header)] header: Header<'_>,
        username: String,
    ) -> fdo::Result<Vec<String>> {
        Self::ensure_user_access(&header, &username, POLKIT_ACTION_MANAGE_FACES).await?;
        self.reconcile_template_owner(&username, Self::username_uid(&username)?)
            .await?;
        let db = self.db.lock().await;
        db.improvable_faces(&username)
            .map_err(Self::map_user_db_error)
    }

    async fn has_enrolled_faces(
        &self,
        #[zbus(header)] header: Header<'_>,
        username: String,
    ) -> fdo::Result<bool> {
        Self::ensure_user_query_access(&header, &username, POLKIT_ACTION_MANAGE_FACES).await?;
        self.reconcile_template_owner(&username, Self::username_uid(&username)?)
            .await?;
        let db = self.db.lock().await;
        db.has_enrolled_faces(&username)
            .map_err(Self::map_user_db_error)
    }

    async fn credential_status(
        &self,
        #[zbus(header)] header: Header<'_>,
        username: String,
    ) -> fdo::Result<(bool, bool)> {
        Self::ensure_user_query_access(&header, &username, POLKIT_ACTION_MANAGE_FACES).await?;
        use gaze_security::keyring::{Backend, credential_present};
        let gnome = credential_present(Backend::Gnome, &username)
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;
        let kwallet = credential_present(Backend::KWallet, &username)
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;
        Ok((gnome, kwallet))
    }

    async fn is_camera_available(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<bool> {
        let caller_uid = Self::caller_uid(&header).await?;
        Ok(Self::seat_camera_available(caller_uid, caller_uid).await)
    }

    async fn benchmark(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<Vec<gaze_core::dbus::BenchmarkResult>> {
        if Self::benchmark_needs_authorization(Self::caller_uid(&header).await?) {
            Self::ensure_authorized(&header, POLKIT_ACTION_MANAGE_CONFIG).await?;
        }

        let Some(slot) = BenchmarkSlot::acquire(&self.benchmark_running) else {
            return Err(fdo::Error::Failed(
                "RETRYABLE: a benchmark is already running".into(),
            ));
        };

        let liveness_arc = self.liveness.clone();
        let ir_liveness_arc = self.ir_liveness.clone();
        let config = self.settings.read().await;
        let sessions = self.capture_models(&config)?;

        self.rt_handle
            .spawn_blocking(move || {
                let _slot = slot;
                let result = run_inference_benchmark(sessions, liveness_arc, ir_liveness_arc);
                drop(config);
                result
            })
            .await
            .map_err(|e| fdo::Error::Failed(format!("benchmark task panicked: {e}")))?
    }

    async fn delete_face(
        &self,
        #[zbus(header)] header: Header<'_>,
        username: String,
        face_name: String,
    ) -> fdo::Result<bool> {
        Self::ensure_face_write_access(&header, &username, POLKIT_ACTION_MANAGE_FACES).await?;
        let mut db = self.db.lock().await;
        db.remove_face(&username, &face_name)
            .map_err(Self::map_user_db_error)?;
        Ok(true)
    }

    async fn rename_face(
        &self,
        #[zbus(header)] header: Header<'_>,
        username: String,
        old_face_name: String,
        new_face_name: String,
    ) -> fdo::Result<bool> {
        Self::ensure_face_write_access(&header, &username, POLKIT_ACTION_MANAGE_FACES).await?;
        let mut db = self.db.lock().await;
        db.rename_face(&username, &old_face_name, &new_face_name)
            .map_err(Self::map_user_db_error)?;
        Ok(true)
    }

    async fn delete_faces(
        &self,
        #[zbus(header)] header: Header<'_>,
        username: String,
    ) -> fdo::Result<bool> {
        Self::ensure_face_write_access(&header, &username, POLKIT_ACTION_MANAGE_FACES).await?;
        // Deleting the faces lifts the lockout too, and the authorization above may be a kept one.
        let duress_locked = self.duress_lockout.is_locked(&username);
        if duress_locked {
            Self::ensure_face_write_access(&header, &username, POLKIT_ACTION_CLEAR_DURESS).await?;
        }
        self.db
            .lock()
            .await
            .clear_user(&username)
            .map_err(Self::map_user_db_error)?;
        if duress_locked {
            self.clear_duress_lockout(&username)?;
        }
        Ok(true)
    }

    async fn duress_locked(
        &self,
        #[zbus(header)] header: Header<'_>,
        username: String,
    ) -> fdo::Result<bool> {
        Self::ensure_user_query_access(&header, &username, POLKIT_ACTION_MANAGE_FACES).await?;
        self.reconcile_template_owner(&username, Self::username_uid(&username)?)
            .await?;
        Ok(self.duress_lockout.is_locked(&username))
    }

    async fn clear_duress(
        &self,
        #[zbus(header)] header: Header<'_>,
        username: String,
    ) -> fdo::Result<bool> {
        // Owning the account does not prove a password login. Root PAM callers
        // clear after successful authentication; manual clears need a fresh challenge.
        Self::ensure_face_write_access(&header, &username, POLKIT_ACTION_CLEAR_DURESS).await?;
        self.clear_duress_lockout(&username)
    }

    // The value depends on who asks, so there is no single value to broadcast. zbus would
    // also build the change signal through this getter without a header, failing every Set.
    #[zbus(property(emits_changed_signal = "false"))]
    async fn pam_internal(
        &self,
        #[zbus(header)] header: Option<Header<'_>>,
    ) -> fdo::Result<Vec<String>> {
        let header =
            header.ok_or_else(|| fdo::Error::Failed("No message header provided".to_string()))?;
        let owner = Self::pam_internal_read_owner(&header).await?;
        let sets = self.pam_internal.lock().await;
        let mut list: Vec<String> = sets
            .get(&owner)
            .map(|senders| senders.values().flatten().cloned().collect())
            .unwrap_or_default();
        list.sort();
        list.dedup();
        Ok(list)
    }

    #[zbus(property)]
    async fn set_pam_internal(
        &self,
        #[zbus(header)] header: Option<Header<'_>>,
        services: Vec<String>,
    ) -> fdo::Result<()> {
        let header =
            header.ok_or_else(|| fdo::Error::Failed("No message header provided".to_string()))?;
        let owner = Self::pam_internal_write_owner(&header).await?;
        let sender = Self::pam_internal_sender(&header)?;
        let mut sets = self.pam_internal.lock().await;
        let set = sets.entry(owner).or_default().entry(sender).or_default();
        set.clear();
        for s in services {
            let normalized = Self::normalize_pam_service(&s);
            if !normalized.is_empty() {
                set.insert(normalized);
            }
        }
        info!(uid = owner, services = ?set, "Updated PAM internal services list");
        Ok(())
    }

    async fn add_pam_internal(
        &self,
        #[zbus(header)] header: Header<'_>,
        service: String,
    ) -> fdo::Result<()> {
        let owner = Self::pam_internal_write_owner(&header).await?;
        let sender = Self::pam_internal_sender(&header)?;
        let normalized = Self::normalize_pam_service(&service);
        if !normalized.is_empty() {
            add_pam_internal_service(
                &mut *self.pam_internal.lock().await,
                owner,
                sender,
                normalized.clone(),
            );
            info!(uid = owner, service = %normalized, "Added to PAM internal services");
        }
        Ok(())
    }

    async fn remove_pam_internal(
        &self,
        #[zbus(header)] header: Header<'_>,
        service: String,
    ) -> fdo::Result<()> {
        let owner = Self::pam_internal_write_owner(&header).await?;
        let normalized = Self::normalize_pam_service(&service);
        if !normalized.is_empty() {
            remove_pam_internal_service(&mut *self.pam_internal.lock().await, owner, &normalized);
            info!(uid = owner, service = %normalized, "Removed from PAM internal services");
        }
        Ok(())
    }

    async fn clear_pam_internal(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<()> {
        let owner = Self::pam_internal_write_owner(&header).await?;
        self.pam_internal.lock().await.remove(&owner);
        info!(uid = owner, "Cleared PAM internal services");
        Ok(())
    }

    #[zbus(property(emits_changed_signal = "invalidates"))]
    async fn config(&self, #[zbus(header)] header: Option<Header<'_>>) -> fdo::Result<DbusConfig> {
        let header =
            header.ok_or_else(|| fdo::Error::Failed("No message header provided".to_string()))?;
        Self::ensure_config_read_access(&header).await?;
        let mut config = self.current_config().await;
        config.security = config.security.effective();
        Ok(config.into())
    }

    #[zbus(property)]
    async fn set_config(
        &self,
        #[zbus(header)] header: Option<Header<'_>>,
        new_config: DbusConfig,
    ) -> fdo::Result<()> {
        let header =
            header.ok_or_else(|| fdo::Error::Failed("No message header provided".to_string()))?;
        Self::ensure_authorized(&header, POLKIT_ACTION_MANAGE_CONFIG).await?;

        let mut new_config: Config = new_config.into();
        self.apply_config(move |current| {
            // Legacy clients do not send these flags; preserve the existing opt-ins.
            new_config.storage.unlock_gnome_keyring = current.storage.unlock_gnome_keyring;
            new_config.storage.unlock_kwallet = current.storage.unlock_kwallet;
            new_config
                .cameras
                .set_ir_frame_size(current.cameras.ir_frame_size());
            new_config.cameras.auto_rotate = current.cameras.auto_rotate;
            // A legacy client cannot see or clear the flag, so treat it as turning the feature
            // off rather than rejecting every later write with an error it cannot act on.
            if new_config.clamp_keyring() {
                warn!(
                    "a legacy config update removed a keyring prerequisite; disabling keyring \
                     unlock"
                );
            }
            Ok(new_config)
        })
        .await
    }

    async fn set_config_with_keyring(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        #[zbus(header)] header: Header<'_>,
        config: zbus::OwnedVariant,
        unlock_gnome_keyring: bool,
    ) -> fdo::Result<()> {
        Self::ensure_authorized(&header, POLKIT_ACTION_MANAGE_CONFIG).await?;
        let mut config = gaze_core::dbus::config_update_from_property(config, unlock_gnome_keyring)
            .map_err(|e| fdo::Error::InvalidArgs(e.to_string()))?;
        self.apply_config(move |current| {
            config.storage.unlock_kwallet = current.storage.unlock_kwallet;
            config
                .cameras
                .set_ir_frame_size(current.cameras.ir_frame_size());
            config.cameras.auto_rotate = current.cameras.auto_rotate;
            // This older client cannot clear a KWallet opt-in when removing prerequisites.
            if config.storage.validate_keyring(&config.liveness).is_err() {
                config.storage.unlock_kwallet = false;
            }
            Ok(config)
        })
        .await?;
        self.config_invalidate(&ctxt).await.map_err(Into::into)
    }

    async fn set_config_with_wallets(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        #[zbus(header)] header: Header<'_>,
        config: zbus::OwnedVariant,
        unlock_gnome_keyring: bool,
        unlock_kwallet: bool,
    ) -> fdo::Result<()> {
        Self::ensure_authorized(&header, POLKIT_ACTION_MANAGE_CONFIG).await?;
        self.replace_config(config, unlock_gnome_keyring, unlock_kwallet, None)
            .await?;
        self.config_invalidate(&ctxt).await.map_err(Into::into)
    }

    #[allow(clippy::too_many_arguments)]
    async fn set_config_with_ir_frame_size(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        #[zbus(header)] header: Header<'_>,
        config: zbus::OwnedVariant,
        unlock_gnome_keyring: bool,
        unlock_kwallet: bool,
        width: u32,
        height: u32,
    ) -> fdo::Result<()> {
        Self::ensure_authorized(&header, POLKIT_ACTION_MANAGE_CONFIG).await?;
        self.replace_config(
            config,
            unlock_gnome_keyring,
            unlock_kwallet,
            Some((width, height)),
        )
        .await?;
        self.config_invalidate(&ctxt).await.map_err(Into::into)
    }

    async fn update_config(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        #[zbus(header)] header: Header<'_>,
        changes: Vec<(String, String)>,
    ) -> fdo::Result<()> {
        Self::ensure_authorized(&header, POLKIT_ACTION_MANAGE_CONFIG).await?;
        self.apply_config(move |current| {
            current
                .with_changes(&changes)
                .map_err(|e| fdo::Error::InvalidArgs(e.to_string()))
        })
        .await?;
        self.config_invalidate(&ctxt).await.map_err(Into::into)
    }

    async fn get_gdm_face_auth(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<bool> {
        Self::ensure_config_read_access(&header).await?;
        run_gdm_task(&self.rt_handle, "read", || {
            Ok(gdm_face_auth_from_dconf()
                .unwrap_or_else(|| std::path::Path::new(GDM_FACE_OVERRIDE_PATH).exists()))
        })
        .await
    }

    async fn set_gdm_face_auth(
        &self,
        #[zbus(header)] header: Header<'_>,
        enabled: bool,
    ) -> fdo::Result<bool> {
        Self::ensure_authorized(&header, POLKIT_ACTION_MANAGE_GDM_PROFILE).await?;
        run_gdm_task(&self.rt_handle, "update", move || {
            write_gdm_face_auth(enabled)
        })
        .await
    }

    #[zbus(signal)]
    pub(super) async fn verify_status(
        ctxt: &SignalEmitter<'_>,
        result: VerifyResult,
        faces: Vec<(String, f64, f64, bool, f64, f64, bool)>,
        rgb_status: CaptureStatus,
        ir_status: CaptureStatus,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub(super) async fn verify_diagnostic(
        ctxt: &SignalEmitter<'_>,
        message: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub(super) async fn face_status(
        ctxt: &SignalEmitter<'_>,
        status: CaptureStatus,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub(super) async fn preview_frame(ctxt: &SignalEmitter<'_>, jpeg: &[u8]) -> zbus::Result<()>;

    #[zbus(signal)]
    pub(super) async fn enroll_status(
        ctxt: &SignalEmitter<'_>,
        face_name: &str,
        progress: u32,
        max: u32,
        is_done: bool,
        msg: EnrollPrompt,
        time_remaining: f64,
    ) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::StepSignal;
    use super::is_kwallet_pam_service;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn step_signal_wakes_a_waiter_without_waiting_for_the_timeout() {
        let signal = Arc::new(StepSignal::default());
        let ready = Arc::new(AtomicBool::new(false));
        let waiter = {
            let signal = signal.clone();
            let ready = ready.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                signal.wait_while(|| !ready.load(Ordering::Relaxed));
                started.elapsed()
            })
        };
        std::thread::sleep(Duration::from_millis(50));
        ready.store(true, Ordering::Relaxed);
        signal.notify();
        assert!(waiter.join().unwrap() < Duration::from_millis(900));
    }

    #[test]
    fn step_signal_returns_at_once_when_nothing_to_wait_for() {
        let signal = StepSignal::default();
        let started = Instant::now();
        signal.wait_while(|| false);
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn only_kde_login_services_may_drive_kwallet() {
        for service in ["sddm", "plasmalogin", "plasmalogin-fingerprint"] {
            assert!(
                is_kwallet_pam_service(service),
                "{service} is a KDE login path"
            );
        }
    }

    #[test]
    fn non_kde_services_are_rejected() {
        for service in [
            "",
            "gdm-face",
            "login",
            "sudo",
            "polkit-1",
            "SDDM",
            "sddm ",
            " sddm",
            "plasmalogin-fingerprint-extra",
            "kde",
        ] {
            assert!(
                !is_kwallet_pam_service(service),
                "{service:?} must not unlock KWallet"
            );
        }
    }
}
