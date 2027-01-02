// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use tracing::debug;

#[derive(Default)]
struct SpectrumBudget {
    frames: u32,
    held: u32,
}

#[derive(Default)]
struct VerifyFrameBudget {
    rgb: SpectrumBudget,
    ir: SpectrumBudget,
}

impl VerifyFrameBudget {
    fn budget(&mut self, spectrum: Spectrum) -> &mut SpectrumBudget {
        match spectrum {
            Spectrum::Rgb => &mut self.rgb,
            Spectrum::Ir => &mut self.ir,
        }
    }

    /// Reset this camera's budget; return whether shared deadlines should reset.
    fn phase_started(&mut self, spectrum: Spectrum, serial_capture: bool) -> bool {
        *self.budget(spectrum) = SpectrumBudget::default();
        serial_capture
    }

    fn frame_spent(&mut self, spectrum: Spectrum, max_frames: u32) -> bool {
        let budget = self.budget(spectrum);
        budget.frames = budget.frames.saturating_add(1);
        budget.frames > max_frames
    }

    fn duress_frame_held(&mut self, spectrum: Spectrum, max_held: u32) {
        let budget = self.budget(spectrum);
        if budget.held < max_held && budget.frames > 0 {
            budget.held += 1;
            budget.frames -= 1;
        }
    }
}

pub(super) enum VerifyMsg {
    PhaseStarted(Spectrum),
    RgbYielded,
    Diagnostic(String),
    Status(Spectrum, CaptureStatus, Option<ndarray::Array1<f32>>, f64),
    Success(Spectrum, ndarray::Array1<f32>),
    Duress(Spectrum),
    DuressHeld(Spectrum, f64),
    AttentionBlocked(Spectrum, bool),
    Unavailable(Spectrum, String),
    Error(String),
}

pub(super) fn should_yield_rgb_to_ir(
    policy: &str,
    run_ir: bool,
    serial_capture: bool,
    rgb_was_lit: bool,
    status: CaptureStatus,
) -> bool {
    if !run_ir || status != CaptureStatus::TooDark {
        return false;
    }
    match policy {
        "and" => false,
        "or" => serial_capture && !rgb_was_lit,
        _ => true,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VerifyGiveUp {
    NoFace,
    NoUsableFrame,
}

impl VerifyGiveUp {
    fn reason(self) -> String {
        match self {
            Self::NoFace => format!(
                "giving up after {}s without a detected face",
                VERIFY_NO_FACE_TIMEOUT.as_secs()
            ),
            Self::NoUsableFrame => format!(
                "giving up after {}s without a usable frame",
                VERIFY_NO_USABLE_TIMEOUT.as_secs()
            ),
        }
    }
}

pub(super) fn falls_back_to_next_system(
    has_fallback: bool,
    face_seen: bool,
    give_up: Option<VerifyGiveUp>,
) -> bool {
    has_fallback && !face_seen && matches!(give_up, None | Some(VerifyGiveUp::NoFace))
}

struct VerifySystem {
    cameras: gaze_core::config::CameraConfig,
    sources: gaze_vision::camera::ConfiguredCameraSources,
    run_rgb: bool,
    run_ir: bool,
}

/// Bound both missing faces and unusable frames: `Clipped` and `Ready` refresh only
/// the face deadline, so framing problems cannot keep verification alive forever.
pub(super) fn verify_deadline(
    last_face_at: Instant,
    last_usable_at: Instant,
) -> tokio::time::Instant {
    tokio::time::Instant::from_std(
        (last_face_at + VERIFY_NO_FACE_TIMEOUT).min(last_usable_at + VERIFY_NO_USABLE_TIMEOUT),
    )
}

pub(super) fn verify_give_up(since_face: Duration, since_usable: Duration) -> Option<VerifyGiveUp> {
    if since_face >= VERIFY_NO_FACE_TIMEOUT {
        return Some(VerifyGiveUp::NoFace);
    }
    if since_usable >= VERIFY_NO_USABLE_TIMEOUT {
        return Some(VerifyGiveUp::NoUsableFrame);
    }
    None
}

static PARALLEL_CAPTURE_FAILED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub(super) fn parallel_capture_failed(key: &str) -> bool {
    PARALLEL_CAPTURE_FAILED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|failed| failed == key)
}

fn remember_parallel_capture_failure(key: &str) {
    let mut failed = PARALLEL_CAPTURE_FAILED
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !failed.iter().any(|known| known == key) {
        failed.push(key.to_string());
    }
}

fn forget_parallel_capture_failure(key: &str) {
    PARALLEL_CAPTURE_FAILED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|failed| failed != key);
}

pub(super) fn retries_serially(
    serial_capture: bool,
    run_rgb: bool,
    run_ir: bool,
    reason: &str,
) -> bool {
    !serial_capture && run_rgb && run_ir && !reason.contains("is not connected")
}

pub(super) fn ir_waits_for_rgb(run_rgb: bool, serial_capture: bool) -> bool {
    run_rgb && serial_capture
}

pub(super) fn rgb_yields_camera_on_budget(run_ir: bool, serial_capture: bool) -> bool {
    run_ir && serial_capture
}

pub(super) fn rgb_budget_hands_over_to_ir(
    policy: &str,
    run_ir: bool,
    serial_capture: bool,
    spectrum: Spectrum,
) -> bool {
    spectrum == Spectrum::Rgb
        && policy == "or"
        && rgb_yields_camera_on_budget(run_ir, serial_capture)
}

pub(super) fn hybrid_auth_passed(
    policy: &str,
    run_rgb: bool,
    run_ir: bool,
    rgb_attempted: bool,
    rgb_status: CaptureStatus,
    rgb_success: bool,
    ir_success: bool,
) -> bool {
    match (run_rgb, run_ir) {
        (true, true) => match policy {
            "or" => rgb_success || ir_success,
            "and" => rgb_success && ir_success,
            // Fallback policy: both spectra must pass unless RGB ran and was too dark to judge.
            _ => {
                if !rgb_attempted {
                    rgb_success && ir_success
                } else if matches!(rgb_status, CaptureStatus::TooDark) {
                    ir_success
                } else {
                    rgb_success && ir_success
                }
            }
        },
        (true, false) => rgb_success,
        (false, true) => ir_success,
        (false, false) => false,
    }
}

pub(super) fn rgb_status_for_policy(
    status: CaptureStatus,
    faceless_for: Duration,
) -> CaptureStatus {
    if status == CaptureStatus::NoFace && faceless_for >= VERIFY_RGB_FACELESS_GRACE {
        CaptureStatus::TooDark
    } else {
        status
    }
}

// Losing RGB is no weaker than covering its lens, which already hands fallback_on_dark to IR.
pub(super) fn ir_continues_without_rgb(policy: &str, run_ir: bool) -> bool {
    run_ir && policy != "and"
}

pub(super) fn rgb_continues_without_ir(policy: &str, run_rgb: bool) -> bool {
    run_rgb && policy != "and"
}

// Unplugging IR must not be weaker than covering it, which fails every policy but `or`.
pub(super) fn rgb_verifies_without_ir(policy: &str, run_rgb: bool) -> bool {
    run_rgb && policy == "or"
}

pub(super) fn auth_streams(
    rgb_device: &str,
    ir_device: &str,
    has_rgb_templates: bool,
    has_ir_templates: bool,
) -> (bool, bool) {
    (
        !rgb_device.is_empty() && has_rgb_templates,
        !ir_device.is_empty() && has_ir_templates,
    )
}

pub(super) fn and_policy_unsatisfiable(
    policy: &str,
    rgb_device: &str,
    ir_device: &str,
    run_rgb: bool,
    run_ir: bool,
) -> bool {
    if policy != "and" || rgb_device.is_empty() || ir_device.is_empty() {
        return false;
    }
    !(run_rgb && run_ir)
}

pub(super) fn process_frame_sync(
    checker: &mut FaceChecker,
    recognizer: &mut FaceRecognizer,
    frame: &Mat,
    keep_liveness_frame: bool,
) -> anyhow::Result<(CaptureStatus, Option<FaceData>)> {
    let (status, result_opt) = checker.capture_status(frame)?;

    if status != CaptureStatus::Usable {
        return Ok((status, None));
    }

    if let Some(res) = result_opt {
        let Some(kpss) = res.kpss else {
            return Ok((status, None));
        };
        let Some(mat_rgb) = res.mat_rgb else {
            return Ok((status, None));
        };

        let aligned = align_face(&mat_rgb, &kpss, 0)?;
        let embedding = recognizer.get_embedding(&aligned)?;

        let Some((x1, y1, x2, y2)) = res.bbox else {
            return Ok((status, None));
        };
        let liveness_frame = if keep_liveness_frame {
            Some(mat_rgb)
        } else {
            None
        };
        Ok((
            status,
            Some(FaceData {
                embedding,
                liveness_frame,
                frame_size: (res.width, res.height),
                bbox: [x1, y1, x2, y2],
                kpss,
                yaw: res.yaw,
                pitch: res.pitch,
            }),
        ))
    } else {
        Ok((status, None))
    }
}

type UnpaddedFrame<'a> = (
    image::ImageBuffer<image::Rgb<u8>, &'a [u8]>,
    [u32; 4],
    [f32; 4],
);

// Strip the square padding first, since its black bars read as a replay bezel
// to the anti-spoof model.
fn unpadded_liveness_frame<'a>(
    data: &'a FaceData,
    spectrum: &str,
) -> anyhow::Result<UnpaddedFrame<'a>> {
    let mat_rgb = data
        .liveness_frame
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("{spectrum}liveness frame was not retained"))?;
    let rgb = mat_to_rgb(mat_rgb)?;
    let (frame_w, frame_h) = data.frame_size;
    let frame_w = frame_w.min(rgb.width()).max(1);
    let frame_h = frame_h.min(rgb.height()).max(1);
    let pad_x = (rgb.width() - frame_w) / 2;
    let pad_y = (rgb.height() - frame_h) / 2;
    let bbox = [
        data.bbox[0] - pad_x as f32,
        data.bbox[1] - pad_y as f32,
        data.bbox[2] - pad_x as f32,
        data.bbox[3] - pad_y as f32,
    ];
    Ok((rgb, [pad_x, pad_y, frame_w, frame_h], bbox))
}

pub(super) fn crop_liveness_face(data: &FaceData) -> anyhow::Result<image::RgbImage> {
    let (rgb, [x, y, w, h], bbox) = unpadded_liveness_frame(data, "")?;
    crate::liveness::crop_face(&*image::imageops::crop_imm(&rgb, x, y, w, h), bbox)
}

pub(super) fn crop_ir_liveness_face(data: &FaceData) -> anyhow::Result<image::RgbImage> {
    let (rgb, [x, y, w, h], bbox) = unpadded_liveness_frame(data, "IR ")?;
    crate::liveness::crop_ir_face(&*image::imageops::crop_imm(&rgb, x, y, w, h), bbox)
}

pub fn load_eye_state(
    inference: &gaze_core::config::InferenceConfig,
) -> anyhow::Result<EyeStateClassifier> {
    let path = crate::models::ensure_eye_state_model(gaze_core::config::MODELS_DIR)?;
    EyeStateClassifier::new_with_inference(&path, inference)
}

pub fn load_ir_liveness(
    inference: &gaze_core::config::InferenceConfig,
) -> anyhow::Result<IrLivenessDetector> {
    let path = crate::models::ensure_ir_liveness_model(gaze_core::config::MODELS_DIR)?;
    IrLivenessDetector::new_with_inference(&path, inference)
}

pub fn load_cached_eye_state(
    inference: &gaze_core::config::InferenceConfig,
) -> anyhow::Result<Option<EyeStateClassifier>> {
    crate::models::cached_eye_state_model(gaze_core::config::MODELS_DIR)?
        .map(|path| EyeStateClassifier::new_with_inference(&path, inference))
        .transpose()
}

pub fn load_cached_ir_liveness(
    inference: &gaze_core::config::InferenceConfig,
) -> anyhow::Result<Option<IrLivenessDetector>> {
    crate::models::cached_ir_liveness_model(gaze_core::config::MODELS_DIR)?
        .map(|path| IrLivenessDetector::new_with_inference(&path, inference))
        .transpose()
}

pub static EYE_STATE_FETCH: AtomicBool = AtomicBool::new(false);
pub static IR_LIVENESS_FETCH: AtomicBool = AtomicBool::new(false);
pub const EYE_STATE_LOAD_FAILED: &str =
    "Duress detection or the attention check needs the eye-state model, but it failed to load";
pub const IR_LIVENESS_LOAD_FAILED: &str = "The IR anti-spoof model is enabled but failed to load";
const OPTIONAL_MODEL_WAIT: Duration = Duration::from_secs(3);

pub fn start_optional_model_fetch<T: Send + 'static>(
    rt_handle: &tokio::runtime::Handle,
    running: &'static AtomicBool,
    slot: Arc<Mutex<Option<T>>>,
    failed: &'static str,
    load: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) {
    if running.swap(true, Ordering::AcqRel) {
        return;
    }
    rt_handle.spawn(async move {
        match tokio::task::spawn_blocking(load).await {
            Ok(Ok(model)) => *slot.lock().await = Some(model),
            Ok(Err(e)) => warn!("{failed}: {e}"),
            Err(e) => warn!("{failed}: the loader panicked: {e}"),
        }
        running.store(false, Ordering::Release);
    });
}

async fn optional_model_ready<T>(slot: Arc<Mutex<Option<T>>>, running: &'static AtomicBool) {
    let deadline = tokio::time::Instant::now() + OPTIONAL_MODEL_WAIT;
    while slot.lock().await.is_none()
        && running.load(Ordering::Acquire)
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub(super) const ATTENTION_CLOSED_THRESHOLD: f32 = 0.5;
// One frame of eye state is too noisy to trust with glasses or distance; a run of
// attentive frames keeps a single misread closed eye from unlocking.
pub(super) const ATTENTION_REQUIRED_FRAMES: u32 = 3;

#[derive(Default)]
pub(super) struct AttentionTracker {
    streak: u32,
}

impl AttentionTracker {
    pub(super) fn observe(&mut self, attentive: bool) -> bool {
        self.streak = if attentive {
            self.streak.saturating_add(1)
        } else {
            0
        };
        self.streak >= ATTENTION_REQUIRED_FRAMES
    }
}

pub(super) fn eye_closed_probabilities(
    eye_state: &Mutex<Option<EyeStateClassifier>>,
    data: &FaceData,
) -> anyhow::Result<[f32; 2]> {
    let frame = data
        .liveness_frame
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("frame was not retained for the eye-state check"))?;
    let eyes =
        eyes_from_kpss(&data.kpss).ok_or_else(|| anyhow::anyhow!("face landmarks are missing"))?;
    let rgb = mat_to_rgb(frame)?;
    let mut guard = eye_state.blocking_lock();
    let classifier = guard.as_mut().ok_or_else(|| {
        anyhow::anyhow!("eye-state check is enabled but the eye-state model is unavailable")
    })?;
    let probabilities = classifier.closed_probabilities(&rgb, [eyes[0], eyes[1]])?;
    debug!(?probabilities, "Eye state probabilities");
    Ok(probabilities)
}

pub(super) fn frame_is_attentive(
    eye_state: &Mutex<Option<EyeStateClassifier>>,
    data: &FaceData,
    known_eye_probabilities: Option<[f32; 2]>,
) -> anyhow::Result<bool> {
    if !gaze_vision::face::is_front_facing(data.yaw, data.pitch) {
        debug!(
            yaw = data.yaw,
            pitch = data.pitch,
            "Attention check rejected frame: not front-facing"
        );
        return Ok(false);
    }
    let probabilities = match known_eye_probabilities {
        Some(probabilities) => probabilities,
        None => eye_closed_probabilities(eye_state, data)?,
    };
    if crate::duress::any_eye_closed(probabilities, ATTENTION_CLOSED_THRESHOLD) {
        debug!(
            ?probabilities,
            threshold = ATTENTION_CLOSED_THRESHOLD,
            "Attention check rejected frame: eyes closed"
        );
        return Ok(false);
    }
    Ok(true)
}

/// One row per enrolled face, holding (name, rgb_sim, rgb_pct, rgb_passed, ir_sim, ir_pct,
/// ir_passed) and sorted best match first.
pub(super) fn build_hybrid_scores(
    db: &UserDatabase,
    username: &str,
    rgb_threshold: f32,
    ir_threshold: f32,
    rgb_embed: Option<&ndarray::Array1<f32>>,
    ir_embed: Option<&ndarray::Array1<f32>>,
) -> Vec<(String, f64, f64, bool, f64, f64, bool)> {
    let rgb_scores = rgb_embed.and_then(|embed| {
        db.match_faces(username, embed, rgb_threshold, Spectrum::Rgb)
            .ok()
    });
    let ir_scores = ir_embed.and_then(|embed| {
        db.match_faces(username, embed, ir_threshold, Spectrum::Ir)
            .ok()
    });

    let mut final_scores = Vec::new();
    if let Ok(faces) = db.list_faces(username) {
        for (name, _, _, _) in faces {
            let (rgb_sim, rgb_pct, rgb_passed) = if let Some(ref scores) = rgb_scores {
                if let Some(score) = scores.iter().find(|s| s.0 == name) {
                    (score.1 as f64, score.2 as f64, score.3)
                } else {
                    (0.0, 0.0, false)
                }
            } else {
                (0.0, 0.0, false)
            };

            let (ir_sim, ir_pct, ir_passed) = if let Some(ref scores) = ir_scores {
                if let Some(score) = scores.iter().find(|s| s.0 == name) {
                    (score.1 as f64, score.2 as f64, score.3)
                } else {
                    (0.0, 0.0, false)
                }
            } else {
                (0.0, 0.0, false)
            };

            final_scores.push((
                name, rgb_sim, rgb_pct, rgb_passed, ir_sim, ir_pct, ir_passed,
            ));
        }
    }

    final_scores.sort_by(|a, b| {
        let a_max = a.1.max(a.4);
        let b_max = b.1.max(b.4);
        b_max
            .partial_cmp(&a_max)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    final_scores
}

impl AuthDaemon {
    pub(super) async fn start_verification(
        &self,
        ctxt: SignalEmitter<'_>,
        header: Header<'_>,
        pam_service: Option<String>,
        require_keyring: bool,
    ) -> fdo::Result<()> {
        if Self::is_polkit_service(pam_service.as_deref()) {
            let agent_uid = Self::caller_pid(&header)
                .await
                .ok()
                .and_then(|pid| Self::polkit_agent_uid_at(std::path::Path::new("/proc"), pid));
            if Self::face_barred_for_admin_prompt(agent_uid) {
                return Err(fdo::Error::AccessDenied(
                    gaze_core::dbus::FACE_BARRED_FOR_ADMIN_PROMPT.into(),
                ));
            }
        }
        let claim = self.check_claim(&header).await?;
        let (caller_uid, target_uid) = Self::ensure_claim_camera_access(&header, &claim).await?;
        let elevating_uid = (gaze_core::config::classify_pam_service(pam_service.as_deref())
            == gaze_core::config::AuthSurface::Elevation)
            .then_some(target_uid);
        let mut rx =
            replace_claim_task(&self.claim_state, &self.active_cancel, claim.epoch).await?;
        let config = self.settings.for_run(&mut rx).await?;
        let (lid_wait, active_session) = tokio::select! {
            biased;
            _ = &mut rx => return Err(fdo::Error::Failed("capture cancelled".into())),
            result = async {
                self.ensure_auth_not_aborted(&header, &config.auth, elevating_uid).await?;
                let (lid, session) = tokio::join!(
                    self.lid_closed_wait(config.auth.abort_if_lid_closed),
                    active_session(),
                );
                Ok::<_, fdo::Error>((lid?, session))
            } => result?,
        };
        let mut sleeping = self.sleeping.clone();
        // Ignore sleep notifications predating this request.
        sleeping.borrow_and_update();

        let resumed = self.resume_pending.load(Ordering::SeqCst);
        let resume_pending = self.resume_pending.clone();

        let username = claim.username.clone();
        let signal_destination = Self::signal_destination(&claim.sender)?;

        let sessions = self.capture_models(&config)?;
        let rgb_models = sessions.rgb;
        let ir_models = sessions.ir;
        let liveness_arc = self.liveness.clone();
        let db_arc = self.db.clone();
        let rgb_threshold = config.security.rgb_threshold();
        let ir_threshold = config.security.ir_threshold();
        let surface = Self::classify_surface(pam_service.as_deref(), active_session.as_ref());
        let lock_elapsed_ms = self.lock_elapsed_ms(active_session.as_ref()).await;
        let delay = Duration::from_millis(config.auth.start_delay_after_lock_ms(
            resumed,
            surface,
            lock_elapsed_ms,
        ));
        info!(
            service = pam_service.as_deref().unwrap_or("<unknown>"),
            ?surface,
            lock_elapsed_ms,
            "Face auth requested"
        );
        let abort_if_lid_closed = config.auth.abort_if_lid_closed;
        let camera_systems = config
            .cameras
            .systems()
            .into_iter()
            .map(|cameras| {
                let sources = resolve_configured_sources(&cameras);
                (cameras, sources)
            })
            .collect::<Vec<_>>();
        let liveness_cfg = config.liveness.clone();
        validate_keyring_verification(
            require_keyring,
            &liveness_cfg,
            self.db.lock().await.is_encrypted(),
        )?;
        let hybrid_policy = config.security.hybrid_policy().to_string();
        let duress_cfg = config.duress.clone();
        let require_attention = config.auth.require_attention;
        // D-Bus handlers run on zbus's runtime, so model retries must use the stored Tokio handle.
        if (duress_cfg.enabled || require_attention) && self.eye_state.lock().await.is_none() {
            let inference = config.inference.clone();
            start_optional_model_fetch(
                &self.rt_handle,
                &EYE_STATE_FETCH,
                self.eye_state.clone(),
                EYE_STATE_LOAD_FAILED,
                move || load_eye_state(&inference),
            );
            let ready = self.rt_handle.spawn(optional_model_ready(
                self.eye_state.clone(),
                &EYE_STATE_FETCH,
            ));
            tokio::select! {
                biased;
                _ = &mut rx => return Err(fdo::Error::Failed("capture cancelled".into())),
                _ = ready => {}
            }
        }
        if liveness_cfg.ir_model_enabled()
            && ir_models.is_some()
            && self.ir_liveness.lock().await.is_none()
        {
            let inference = config.inference.clone();
            start_optional_model_fetch(
                &self.rt_handle,
                &IR_LIVENESS_FETCH,
                self.ir_liveness.clone(),
                IR_LIVENESS_LOAD_FAILED,
                move || load_ir_liveness(&inference),
            );
            let ready = self.rt_handle.spawn(optional_model_ready(
                self.ir_liveness.clone(),
                &IR_LIVENESS_FETCH,
            ));
            tokio::select! {
                biased;
                _ = &mut rx => return Err(fdo::Error::Failed("capture cancelled".into())),
                _ = ready => {}
            }
        }
        let ir_liveness_arc = self.ir_liveness.clone();
        let eye_state_arc = self.eye_state.clone();
        let duress_lockout = self.duress_lockout.clone();
        let duress_locked = duress_lockout.is_locked(&username);
        let camera_lease = self.camera_lease.clone();
        let warm_ir = self.warm_ir.clone();
        let conn = ctxt.connection().clone();
        let path = ctxt.path().to_owned();

        self.rt_handle.spawn(async move {
            let ctxt = match SignalEmitter::new(&conn, path) {
                Ok(emitter) => emitter.set_destination(signal_destination),
                Err(e) => {
                    error!("Failed to create signal emitter: {e}");
                    return;
                }
            };

            if (duress_cfg.enabled || require_attention) && eye_state_arc.lock().await.is_none() {
                let diagnostic = if duress_cfg.enabled {
                    error!("Duress detection is enabled but the eye-state model is unavailable");
                    DURESS_MODEL_MISSING_DIAGNOSTIC
                } else {
                    error!("The attention check is enabled but the eye-state model is unavailable");
                    ATTENTION_MODEL_MISSING_DIAGNOSTIC
                };
                let diagnostic = format!(
                    "{diagnostic} Check `{}`.",
                    gaze_core::init::InitSystem::detect().logs(50)
                );
                let _ = Self::verify_diagnostic(&ctxt, &diagnostic).await;
                let _ = Self::verify_status(
                    &ctxt,
                    VerifyResult::VerifyNoMatch,
                    Vec::new(),
                    CaptureStatus::Unused,
                    CaptureStatus::Unused,
                )
                .await;
                return;
            }

            if duress_locked {
                info!(
                    "Face authentication for {} is locked after a duress signal until a password login",
                    username
                );
                let _ = Self::verify_diagnostic(&ctxt, DURESS_LOCKED_DIAGNOSTIC).await;
                let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), CaptureStatus::Unused, CaptureStatus::Unused).await;
                return;
            }

            let db = db_arc.lock().await;
            let faces_list = db.list_faces(&username).unwrap_or_default();
            let mut has_rgb_templates = false;
            let mut has_ir_templates = false;
            for (_, _, has_rgb, has_ir) in &faces_list {
                if *has_rgb {
                    has_rgb_templates = true;
                }
                if *has_ir {
                    has_ir_templates = true;
                }
            }
            drop(db);

            let mut any_streams = false;
            let mut systems = Vec::new();
            for (index, (cameras, sources)) in camera_systems.into_iter().enumerate() {
                let (run_rgb, run_ir) = auth_streams(
                    sources.rgb.first(),
                    &sources.ir,
                    has_rgb_templates,
                    has_ir_templates,
                );
                if !run_rgb && !run_ir {
                    continue;
                }
                any_streams = true;
                if and_policy_unsatisfiable(&hybrid_policy, sources.rgb.first(), &sources.ir, run_rgb, run_ir) {
                    warn!(
                        camera_system = index,
                        "Hybrid policy \"and\" cannot be met on this camera system; skipping it"
                    );
                    continue;
                }
                systems.push(VerifySystem { cameras, sources, run_rgb, run_ir });
            }

            if !any_streams {
                error!("No matching templates or cameras configured for auth");
                let _ = Self::verify_diagnostic(&ctxt, "No enrolled face matches a configured camera. Enroll a face, or check the camera settings.").await;
                // Idle rather than no-face: nothing a retry could change.
                let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), CaptureStatus::Unused, CaptureStatus::Unused).await;
                return;
            }

            if systems.is_empty() {
                error!(
                    has_rgb_templates,
                    has_ir_templates,
                    "Hybrid policy \"and\" requires both spectra but {} has no {} templates; \
                     refusing to authenticate on one spectrum. Re-enroll to cover both.",
                    username,
                    if has_rgb_templates { "IR" } else { "RGB" }
                );
                let _ = Self::verify_diagnostic(&ctxt, &format!(
                    "The \"and\" policy needs both cameras, but no {} captures are enrolled. Run `gaze refine-face` to add them.",
                    if has_rgb_templates { "IR" } else { "RGB" }
                )).await;
                let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), CaptureStatus::Unused, CaptureStatus::Unused).await;
                return;
            }

            let mut delay = delay;
            let mut lid_wait = lid_wait;
            let mut held = false;
            let mut system_index = 0usize;
            loop {
                match hold_for_sleep(&mut sleeping, &mut rx, lid_wait).await {
                    SleepHold::Awake => {}
                    SleepHold::Resumed => {
                        held = true;
                        delay = Duration::from_millis(config.auth.resume_grace_ms);
                    }
                    SleepHold::Cancelled => {
                        info!("VerifyStart: cancelled while the system was suspending");
                        let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), CaptureStatus::Unused, CaptureStatus::Unused).await;
                        return;
                    }
                    SleepHold::LidClosed => {
                        warn!("Laptop lid is closed, aborting face auth");
                        let _ = Self::verify_diagnostic(&ctxt, LID_CLOSED_DIAGNOSTIC).await;
                        let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), CaptureStatus::Unused, CaptureStatus::Unused).await;
                        return;
                    }
                }
                lid_wait = false;

                if !delay.is_zero() {
                    info!(?delay, resumed = resumed || held, ?surface, "Delaying face auth before capture");
                    tokio::select! {
                        biased;
                        _ = &mut rx => {
                            info!("VerifyStart: cancelled during start delay");
                            let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), CaptureStatus::Unused, CaptureStatus::Unused).await;
                            return;
                        }
                        changed = sleeping.changed() => {
                            if changed.is_err() {
                                let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), CaptureStatus::Unused, CaptureStatus::Unused).await;
                                return;
                            }
                            held = true;
                            delay = Duration::from_millis(config.auth.resume_grace_ms);
                            continue;
                        }
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
                let _camera_lease_guard = match acquire_camera_lease(
                    &camera_lease,
                    &mut rx,
                    Some(&mut sleeping),
                    async {
                        if abort_if_lid_closed && Self::is_lid_closed().await {
                            warn!("Laptop lid is closed, aborting face auth");
                            return false;
                        }
                        // Check the seat last, after all other waits.
                        let allowed = Self::seat_camera_available(caller_uid, target_uid).await;
                        if !allowed {
                            warn!("VerifyStart: seat camera access changed before capture");
                        }
                        allowed
                    },
                ).await {
                    Ok(guard) => guard,
                    Err(CameraLeaseError::SleepChanged) => {
                        held = true;
                        delay = Duration::from_millis(config.auth.resume_grace_ms);
                        continue;
                    }
                    Err(reason) => {
                        info!(?reason, "VerifyStart: camera lease refused");
                        if reason == CameraLeaseError::AccessDenied {
                            let _ = Self::verify_diagnostic(&ctxt, "The camera cannot be used right now: the lid is closed or another session holds the seat.").await;
                        }
                        let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), CaptureStatus::Unused, CaptureStatus::Unused).await;
                        return;
                    }
                };
                if duress_lockout.is_locked(&username)
                    || rx.try_recv() != Err(oneshot::error::TryRecvError::Empty)
                {
                    if duress_lockout.is_locked(&username) {
                        let _ = Self::verify_diagnostic(&ctxt, DURESS_LOCKED_DIAGNOSTIC).await;
                    }
                    let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), CaptureStatus::Unused, CaptureStatus::Unused).await;
                    return;
                }
                if !acknowledge_resume(&mut sleeping, &resume_pending) {
                    held = true;
                    delay = Duration::from_millis(config.auth.resume_grace_ms);
                    continue;
                }
                let system = &systems[system_index];
                let has_fallback = system_index + 1 < systems.len();
                let rgb_device = system.sources.rgb.clone();
                let ir_device = system.sources.ir.clone();
                let ir_node = system.sources.ir_node.clone();
                let parallel_key = format!("{rgb_device:?}|{ir_device}");
                let serial_capture = system.sources.serial_capture || parallel_capture_failed(&parallel_key);
                let emitter_enabled = system.cameras.emitter_enabled;
                let mut system_config: Config = (*config).clone();
                system_config.cameras = system.cameras.clone();
                let mut run_rgb = system.run_rgb;
                let mut run_ir = system.run_ir;
                if run_ir && rgb_verifies_without_ir(&hybrid_policy, run_rgb) {
                    let source = ir_device.clone();
                    let disconnected = tokio::task::spawn_blocking(move || {
                        gaze_vision::camera::camera_disconnected(&source, false, false)
                    })
                    .await
                    .unwrap_or(false);
                    if disconnected {
                        warn!("VerifyStart: IR camera {ir_device:?} is not connected; continuing with RGB only");
                        let _ = Self::verify_diagnostic(&ctxt, "IR camera is not connected; continuing with the RGB camera").await;
                        run_ir = false;
                    }
                }

                let orientation_watch = OrientationWatch::start(config.cameras.auto_rotate).await;
                let orientation = orientation_watch.as_ref().map(OrientationWatch::handle);

                info!(
                    liveness_enabled = liveness_cfg.enabled,
                    liveness_threshold = liveness_cfg.effective_threshold(),
                    run_rgb = run_rgb,
                    run_ir = run_ir,
                    serial_capture = serial_capture,
                    camera_system = system_index,
                    "VerifyStart: sensing faces for user {}",
                    username
                );

                let (result_tx, mut result_rx) = tokio::sync::mpsc::channel::<VerifyMsg>(10);
                let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
                // Signals that the RGB phase released its camera so the IR thread can take it,
                // letting single-function UVC devices (e.g. Logitech Brio) run hybrid verify.
                let rgb_phase_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let rgb_yield = Arc::new(std::sync::atomic::AtomicBool::new(false));

                let mut prewarmed_ir = warm_ir
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                    .map(|slot| slot.camera);
                if (!run_ir || ir_waits_for_rgb(run_rgb, serial_capture))
                    && let Some(stale) = prewarmed_ir.take()
                {
                    let _ = tokio::task::spawn_blocking(move || drop(stale)).await;
                }

                let mut rgb_thread = None;
                if let Some(rgb_models) = rgb_models.clone().filter(|_| run_rgb) {
                    let detector_arc = rgb_models.detector;
                    let recognizer_rgb_arc = rgb_models.recognizer;
                    let stop_clone = stop_flag.clone();
                    let tx = result_tx.clone();
                    let detector_arc = detector_arc.clone();
                    let config_clone = system_config.clone();
                    let recognizer_rgb_arc = recognizer_rgb_arc.clone();
                    let liveness_arc = liveness_arc.clone();
                    let db_arc = db_arc.clone();
                    let username_clone = username.clone();
                    let liveness_enabled = liveness_cfg.enabled;
                    let liveness_threshold = liveness_cfg.effective_threshold();
                    let rgb_device_clone = rgb_device.clone();
                    let rgb_phase_done_clone = rgb_phase_done.clone();
                    let rgb_yield_clone = rgb_yield.clone();
                    let hybrid_policy_clone = hybrid_policy.clone();
                    let orientation_clone = orientation.clone();
                    let eye_state_arc = eye_state_arc.clone();
                    let duress_enabled = duress_cfg.enabled;
                    let require_attention = require_attention;
                    let duress_threshold = duress_cfg.effective_closed_threshold();
                    let duress_hold = duress_cfg.effective_hold();

                    rgb_thread = Some(std::thread::spawn(move || {
                        // Set on every exit path (incl. panic) once the RGB camera is released.
                        // Declared before `cam` so `cam` drops first and release precedes the signal.
                        struct RgbPhaseGuard(Arc<std::sync::atomic::AtomicBool>);
                        impl Drop for RgbPhaseGuard {
                            fn drop(&mut self) {
                                self.0.store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                        }
                        let _rgb_phase_guard = RgbPhaseGuard(rgb_phase_done_clone);
                        // In serial mode (IR also runs) yield the camera after a budget even
                        // without a match, so the IR spectrum can still be captured.
                        let rgb_deadline = rgb_yields_camera_on_budget(run_ir, serial_capture)
                            .then(|| Instant::now() + VERIFY_SERIAL_RGB_BUDGET);
                        let handoff_due = || {
                            rgb_yield_clone.load(std::sync::atomic::Ordering::Relaxed)
                                || rgb_deadline.is_some_and(|deadline| Instant::now() >= deadline)
                        };
                        let mut yielded_to_ir = false;

                        let mut cam = match Camera::open_rgb_privileged(
                            &rgb_device_clone,
                            config_clone.cameras.nonphysical_rgb_opt_in(),
                        ) {
                            Ok(c) => c,
                            Err(e) => {
                                let _ = tx.blocking_send(VerifyMsg::Unavailable(Spectrum::Rgb, format!("RGB Camera open error: {e}")));
                                return;
                            }
                        };
                        debug!("RGB camera opened successfully at: {}", rgb_device_clone);
                        let _ = tx.blocking_send(VerifyMsg::PhaseStarted(Spectrum::Rgb));

                        let mut checker = FaceChecker::new(detector_arc, &config_clone, Spectrum::Rgb, false)
                            .with_orientation(orientation_clone);
                        let mut warmup = RgbWarmupGate::new(config_clone.cameras.dark_luma_threshold);
                        // A bright background can settle the whole-frame gate while the face
                        // is still underexposed. Give face exposure its own bounded warmup.
                        let mut face_warmup = RgbWarmupGate::new(config_clone.cameras.dark_luma_threshold);
                        let mut logged_dark_stream = false;
                        let mut rgb_was_lit = false;
                        let mut logged_rgb_luma_statuses = Vec::new();
                        let mut live_scores: Vec<f32> = Vec::new();
                        let mut landmark_seq: Vec<[(f32, f32); 5]> = Vec::new();
                        let mut duress = DuressTracker::new(duress_hold);
                        let mut attention = AttentionTracker::default();
                        let mut attention_blocked = false;

                        while let Some(frame) = cam.next_until(|| {
                            stop_clone.load(std::sync::atomic::Ordering::Relaxed) || handoff_due()
                        }) {
                            // Serial mode hands the camera to the IR phase even without a
                            // match, so hybrid auth can still capture the IR spectrum.
                            if stop_clone.load(std::sync::atomic::Ordering::Relaxed) || handoff_due() {
                                break;
                            }

                            match warmup.classify_with_luma(&frame) {
                                (RgbFrameKind::Lit, _) => rgb_was_lit = true,
                                (RgbFrameKind::WarmupDark, _) => continue,
                                (RgbFrameKind::SettledDark, luma) => {
                                    if !logged_dark_stream {
                                        let message = format!(
                                            "RGB stream remains dark after warmup: mean_luma={luma}"
                                        );
                                        info!("{message}");
                                        let _ = tx.blocking_send(VerifyMsg::Diagnostic(message));
                                        logged_dark_stream = true;
                                    }
                                }
                                (RgbFrameKind::SteadyDark, luma) => {
                                    if !logged_dark_stream {
                                        let message = format!(
                                            "RGB stream never brightened: mean_luma={luma}"
                                        );
                                        info!("{message}");
                                        let _ = tx.blocking_send(VerifyMsg::Diagnostic(message));
                                        logged_dark_stream = true;
                                    }
                                }
                            }

                            let frame = checker.orient(frame);
                            let (status, embed_opt) = {
                                let mut recognizer = recognizer_rgb_arc.blocking_lock();
                                match process_frame_sync(&mut checker, &mut recognizer, &frame, liveness_enabled || duress_enabled || require_attention) {
                                    Ok(res) => res,
                                    Err(error) => {
                                        let message = format!("RGB inference failed: {error:#}");
                                        error!("{message}");
                                        let _ = tx.blocking_send(VerifyMsg::Error(message));
                                        return;
                                    }
                                }
                            };
                            if checker.take_rotation_changed() {
                                landmark_seq.clear();
                            }
                            debug!("Processed RGB frame: status={:?}, embedding_extracted={}", status, embed_opt.is_some());

                            if let Some(luma) = checker.rgb_face_luma() {
                                let frame_kind = face_warmup.classify_mean_luma(luma.mean);
                                debug!(
                                    mean_luma = luma.mean,
                                    ?frame_kind,
                                    "RGB face exposure"
                                );
                                if frame_kind == RgbFrameKind::WarmupDark {
                                    continue;
                                }
                            }

                            if let Some(luma) = checker.rgb_face_luma()
                                && !logged_rgb_luma_statuses.contains(&status)
                            {
                                let message = format!(
                                    "RGB face region: mean_luma={}, rolling_mean_luma={:.1}, threshold={}, status={status:?}",
                                    luma.mean, luma.rolling_mean, luma.threshold
                                );
                                info!("{message}");
                                let _ = tx.blocking_send(VerifyMsg::Diagnostic(message));
                                logged_rgb_luma_statuses.push(status);
                            }

                            let latest_embed = embed_opt.as_ref().map(|d| d.embedding.clone());
                            let status_sent = tx.try_send(VerifyMsg::Status(Spectrum::Rgb, status, latest_embed, cam.fps())).is_ok();

                            if should_yield_rgb_to_ir(&hybrid_policy_clone, run_ir, serial_capture, rgb_was_lit, status) {
                                yielded_to_ir = true;
                                break;
                            }

                            if status == CaptureStatus::Usable && let Some(data) = embed_opt {
                                let threshold = rgb_threshold;
                                let db = db_arc.blocking_lock();
                                let scores = match db.match_faces(&username_clone, &data.embedding, threshold, Spectrum::Rgb) {
                                    Ok(s) => s,
                                    Err(e) => {
                                        let _ = tx.blocking_send(VerifyMsg::Error(format!("DB error: {e}")));
                                        return;
                                    }
                                };
                                drop(db);

                                debug!("RGB match scores: {:?}", scores);

                                let matched = scores.iter().any(|(_, _, _, passed, _)| *passed);
                                if matched {
                                    let mut eye_probabilities = None;
                                    if duress_enabled {
                                        let probabilities = match eye_closed_probabilities(&eye_state_arc, &data) {
                                            Ok(probabilities) => probabilities,
                                            Err(e) => {
                                                let _ = tx.blocking_send(VerifyMsg::Error(format!("Duress check failed: {e}")));
                                                return;
                                            }
                                        };
                                        eye_probabilities = Some(probabilities);
                                        let closed = crate::duress::any_eye_closed(probabilities, duress_threshold);
                                        if duress.observe(closed, Instant::now()) {
                                            let _ = tx.blocking_send(VerifyMsg::Duress(Spectrum::Rgb));
                                            return;
                                        }
                                        if closed {
                                            attention.observe(false);
                                            if status_sent {
                                                let _ = tx.blocking_send(VerifyMsg::DuressHeld(Spectrum::Rgb, cam.fps()));
                                            }
                                            continue;
                                        }
                                    }

                                    if require_attention {
                                        let attentive = match frame_is_attentive(&eye_state_arc, &data, eye_probabilities) {
                                            Ok(attentive) => attentive,
                                            Err(e) => {
                                                let _ = tx.blocking_send(VerifyMsg::Error(format!("Attention check failed: {e}")));
                                                return;
                                            }
                                        };
                                        let passed = attention.observe(attentive);
                                        let blocked = !passed && (attention_blocked || !attentive);
                                        if blocked != attention_blocked {
                                            attention_blocked = blocked;
                                            let _ = tx.blocking_send(VerifyMsg::AttentionBlocked(Spectrum::Rgb, blocked));
                                        }
                                        if !passed {
                                            continue;
                                        }
                                    }

                                    if duress_enabled && !duress.open_confirmed() {
                                        continue;
                                    }

                                    let mut liveness_passed = true;
                                    if liveness_enabled {
                                        if let Some(eyes) = eyes_from_kpss(&data.kpss) {
                                            landmark_seq.push(eyes);
                                        }
                                        let liveness_face = match crop_liveness_face(&data) {
                                            Ok(face) => face,
                                            Err(e) => {
                                                error!("Liveness crop failed: {e}");
                                                continue;
                                            }
                                        };
                                        let mut live_guard = liveness_arc.blocking_lock();
                                        let Some(detector) = live_guard.as_mut() else {
                                            let _ = tx.blocking_send(VerifyMsg::Error(
                                                "Liveness is enabled but the anti-spoof model is unavailable".to_string(),
                                            ));
                                            return;
                                        };
                                        let live_score = match detector.live_score(&liveness_face) {
                                            Ok(score) => score,
                                            Err(e) => {
                                                let _ = tx.blocking_send(VerifyMsg::Error(format!(
                                                    "Liveness inference failed: {e}"
                                                )));
                                                return;
                                            }
                                        };
                                        drop(live_guard);
                                        live_scores.push(live_score);

                                        let model_pass = crate::liveness::liveness_passes(&live_scores, liveness_threshold as f32);
                                        let motion = crate::liveness::eye_motion_is_live(&landmark_seq, None);
                                        let confirmed_static = crate::liveness::confirmed_static(&motion);
                                        liveness_passed = model_pass && !confirmed_static;

                                        debug!(
                                            "Liveness checked: score={:?}, pass={}, motion={:?}, confirmed_static={}, overall={}",
                                            live_scores,
                                            model_pass,
                                            motion,
                                            confirmed_static,
                                            liveness_passed
                                        );
                                    }

                                    if liveness_passed {
                                        let _ = tx.blocking_send(VerifyMsg::Success(Spectrum::Rgb, data.embedding));
                                        return;
                                    }
                                }
                            }
                        }

                        yielded_to_ir |= handoff_due();
                        if stop_clone.load(std::sync::atomic::Ordering::Relaxed) {
                            return;
                        }
                        if yielded_to_ir {
                            if serial_capture {
                                let _ = tx.blocking_send(VerifyMsg::RgbYielded);
                            }
                        } else {
                            // A device taken by another program only fails once it tries to stream,
                            // so this is where "already in use" surfaces.
                            let reason = cam.take_stream_error().unwrap_or_else(|| {
                                "RGB camera stream stopped unexpectedly".to_string()
                            });
                            let _ = tx.blocking_send(VerifyMsg::Unavailable(Spectrum::Rgb, reason));
                        }
                    }));
                }

                let mut ir_thread = None;
                if let Some(ir_models) = ir_models.clone().filter(|_| run_ir) {
                    let stop_clone = stop_flag.clone();
                    let tx = result_tx.clone();
                    let detector_arc = ir_models.detector;
                    let config_clone = system_config.clone();
                    let recognizer_ir_arc = ir_models.recognizer;
                    let db_arc = db_arc.clone();
                    let username_clone = username.clone();
                    let liveness_enabled = liveness_cfg.enabled;
                    let ir_model = liveness_cfg.ir_model_enabled();
                    let ir_liveness_threshold = liveness_cfg.effective_ir_threshold();
                    let ir_liveness_arc = ir_liveness_arc.clone();
                    let ir_device_clone = ir_device.clone();
                    let ir_node_clone = ir_node.clone();
                    let rgb_phase_done_clone = rgb_phase_done.clone();
                    let orientation_clone = orientation.clone();
                    let eye_state_arc = eye_state_arc.clone();
                    let duress_enabled = duress_cfg.enabled;
                    let require_attention = require_attention;
                    let duress_threshold = duress_cfg.effective_closed_threshold();
                    let duress_hold = duress_cfg.effective_hold();

                    ir_thread = Some(std::thread::spawn(move || {
                        if ir_model && ir_liveness_arc.blocking_lock().is_none() {
                            let _ = tx.blocking_send(VerifyMsg::Error(
                                "The IR anti-spoof model is enabled but unavailable".to_string(),
                            ));
                            return;
                        }

                        // Wait for RGB to release its camera before opening IR and firing the emitter,
                        // so single-function devices keep one live stream. Bail if verify passed.
                        if ir_waits_for_rgb(run_rgb, serial_capture) {
                            while !rgb_phase_done_clone.load(std::sync::atomic::Ordering::Relaxed)
                                && !stop_clone.load(std::sync::atomic::Ordering::Relaxed)
                            {
                                std::thread::sleep(std::time::Duration::from_millis(20));
                            }
                            if stop_clone.load(std::sync::atomic::Ordering::Relaxed) {
                                return;
                            }
                        }

                        let mut emitter = EmitterGuard::engage(
                            &CameraKind::Ir { source: ir_device_clone.clone(), node: ir_node_clone.clone() },
                            emitter_enabled
                        );
                        if let Some(message) = emitter.activation_message() {
                            let _ = tx.blocking_send(VerifyMsg::Diagnostic(message.to_owned()));
                        }

                        let mut cam = match Camera::open_ir_privileged_with_prewarm(
                            &ir_device_clone,
                            config_clone.cameras.ir_frame_size(),
                            config_clone.cameras.ir_bridge_source(),
                            prewarmed_ir,
                        ) {
                            Ok(c) => c,
                            Err(e) => {
                                let _ = tx.blocking_send(VerifyMsg::Unavailable(Spectrum::Ir, format!("IR Camera open error: {e}")));
                                return;
                            }
                        };
                        debug!("IR camera opened successfully at: {}", ir_device_clone);

                        let _ = tx.blocking_send(VerifyMsg::PhaseStarted(Spectrum::Ir));

                        let mut checker = FaceChecker::new(detector_arc, &config_clone, Spectrum::Ir, false)
                            .with_orientation(orientation_clone);
                        let mut dark_gate = IrDarkFrameGate::new(config_clone.cameras.dark_luma_threshold);
                        let mut logged_lit_luma = false;
                        let mut logged_dark_luma = false;
                        let mut landmark_seq: Vec<[(f32, f32); 5]> = Vec::new();
                        let mut ir_live_scores: Vec<f32> = Vec::new();
                        let mut duress = DuressTracker::new(duress_hold);
                        let mut attention = AttentionTracker::default();
                        let mut attention_blocked = false;

                        while let Some(sample) = cam.next_ir_sample_interruptible(
                            &stop_clone,
                            dark_gate.sample_min_lit_luma(),
                        ) {
                            if stop_clone.load(std::sync::atomic::Ordering::Relaxed) {
                                break;
                            }
                            emitter.stream_started();

                            let (luma, frame_opt) = match sample {
                                IrSample::Lit { frame, luma } => (luma, Some(frame)),
                                IrSample::Dark { luma } => (luma, None),
                            };
                            let frame_kind = dark_gate.classify_luma(luma);
                            debug!(
                                mean_luma = luma,
                                threshold = config_clone.cameras.dark_luma_threshold,
                                ?frame_kind,
                                "IR frame exposure"
                            );
                            let frame = match frame_kind {
                                IrFrameKind::Lit => {
                                    if !logged_lit_luma {
                                        let message = format!(
                                            "IR stream produced a lit frame: mean_luma={luma}"
                                        );
                                        info!("{message}");
                                        let _ = tx.blocking_send(VerifyMsg::Diagnostic(message));
                                        logged_lit_luma = true;
                                    }
                                    match frame_opt {
                                        Some(frame) => frame,
                                        None => continue,
                                    }
                                }
                                // A gap between emitter strobes, not a fault, so drop it silently.
                                IrFrameKind::StrobeDark => continue,
                                IrFrameKind::EmitterDark => {
                                    if !logged_dark_luma {
                                        let message = format!(
                                            "IR stream remains dark after emitter warmup: mean_luma={luma}"
                                        );
                                        info!("{message}");
                                        let _ = tx.blocking_send(VerifyMsg::Diagnostic(message));
                                        logged_dark_luma = true;
                                    }
                                    let _ = tx.try_send(VerifyMsg::Status(Spectrum::Ir, CaptureStatus::TooDark, None, cam.fps()));
                                    continue;
                                }
                            };

                            let frame = checker.orient(frame);
                            let (status, embed_opt) = {
                                let mut recognizer = recognizer_ir_arc.blocking_lock();
                                match process_frame_sync(&mut checker, &mut recognizer, &frame, ir_model || duress_enabled || require_attention) {
                                    Ok(res) => res,
                                    Err(error) => {
                                        let message = format!("IR inference failed: {error:#}");
                                        error!("{message}");
                                        let _ = tx.blocking_send(VerifyMsg::Error(message));
                                        return;
                                    }
                                }
                            };
                            if checker.take_rotation_changed() {
                                landmark_seq.clear();
                            }
                            debug!("Processed IR frame: status={:?}, embedding_extracted={}", status, embed_opt.is_some());

                            let latest_embed = embed_opt.as_ref().map(|d| d.embedding.clone());
                            let status_sent = tx.try_send(VerifyMsg::Status(Spectrum::Ir, status, latest_embed, cam.fps())).is_ok();

                            if status == CaptureStatus::Usable && let Some(data) = embed_opt {
                                let threshold = ir_threshold;
                                let db = db_arc.blocking_lock();
                                let scores = match db.match_faces(&username_clone, &data.embedding, threshold, Spectrum::Ir) {
                                    Ok(s) => s,
                                    Err(e) => {
                                        let _ = tx.blocking_send(VerifyMsg::Error(format!("DB error: {e}")));
                                        return;
                                    }
                                };
                                drop(db);

                                debug!("IR match scores: {:?}", scores);

                                let matched = scores.iter().any(|(_, _, _, passed, _)| *passed);
                                if matched {
                                    let mut eye_probabilities = None;
                                    if duress_enabled {
                                        let probabilities = match eye_closed_probabilities(&eye_state_arc, &data) {
                                            Ok(probabilities) => probabilities,
                                            Err(e) => {
                                                let _ = tx.blocking_send(VerifyMsg::Error(format!("Duress check failed: {e}")));
                                                return;
                                            }
                                        };
                                        eye_probabilities = Some(probabilities);
                                        let closed = crate::duress::any_eye_closed(probabilities, duress_threshold);
                                        if duress.observe(closed, Instant::now()) {
                                            let _ = tx.blocking_send(VerifyMsg::Duress(Spectrum::Ir));
                                            return;
                                        }
                                        if closed {
                                            attention.observe(false);
                                            if status_sent {
                                                let _ = tx.blocking_send(VerifyMsg::DuressHeld(Spectrum::Ir, cam.fps()));
                                            }
                                            continue;
                                        }
                                    }

                                    if require_attention {
                                        let attentive = match frame_is_attentive(&eye_state_arc, &data, eye_probabilities) {
                                            Ok(attentive) => attentive,
                                            Err(e) => {
                                                let _ = tx.blocking_send(VerifyMsg::Error(format!("Attention check failed: {e}")));
                                                return;
                                            }
                                        };
                                        let passed = attention.observe(attentive);
                                        let blocked = !passed && (attention_blocked || !attentive);
                                        if blocked != attention_blocked {
                                            attention_blocked = blocked;
                                            let _ = tx.blocking_send(VerifyMsg::AttentionBlocked(Spectrum::Ir, blocked));
                                        }
                                        if !passed {
                                            continue;
                                        }
                                    }

                                    if duress_enabled && !duress.open_confirmed() {
                                        continue;
                                    }

                                    let mut liveness_passed = true;
                                    if liveness_enabled {
                                        if let Some(eyes) = eyes_from_kpss(&data.kpss) {
                                            landmark_seq.push(eyes);
                                        }
                                        let motion = crate::liveness::eye_motion_is_live(&landmark_seq, None);
                                        if ir_model {
                                            let liveness_face = match crop_ir_liveness_face(&data) {
                                                Ok(face) => face,
                                                Err(e) => {
                                                    error!("IR liveness crop failed: {e}");
                                                    continue;
                                                }
                                            };
                                            let mut live_guard = ir_liveness_arc.blocking_lock();
                                            let Some(detector) = live_guard.as_mut() else {
                                                let _ = tx.blocking_send(VerifyMsg::Error(
                                                    "The IR anti-spoof model is enabled but unavailable".to_string(),
                                                ));
                                                return;
                                            };
                                            let live_score = match detector.live_score(&liveness_face) {
                                                Ok(score) => score,
                                                Err(e) => {
                                                    let _ = tx.blocking_send(VerifyMsg::Error(format!(
                                                        "IR liveness inference failed: {e}"
                                                    )));
                                                    return;
                                                }
                                            };
                                            drop(live_guard);
                                            ir_live_scores.push(live_score);
                                            liveness_passed = crate::liveness::ir_liveness_passes(
                                                &ir_live_scores,
                                                ir_liveness_threshold as f32,
                                                &motion,
                                            );
                                        } else {
                                            liveness_passed = crate::liveness::motion_confirms_live(
                                                &motion,
                                                crate::liveness::MIN_MOTION_PAIRS,
                                            );
                                        }

                                        debug!(
                                            "Liveness checked (IR): scores={:?}, motion={:?}, overall={}",
                                            ir_live_scores,
                                            motion,
                                            liveness_passed
                                        );
                                    }

                                    if liveness_passed {
                                        let _ = tx.blocking_send(VerifyMsg::Success(Spectrum::Ir, data.embedding));
                                        return;
                                    }
                                }
                            }
                        }

                        if !stop_clone.load(std::sync::atomic::Ordering::Relaxed) {
                            let reason = cam.take_stream_error().unwrap_or_else(|| {
                                "IR camera stream stopped unexpectedly".to_string()
                            });
                            let _ = tx.blocking_send(VerifyMsg::Unavailable(Spectrum::Ir, reason));
                        }
                    }));
                }

                drop(result_tx);

                let mut last_emitted_status: Option<CaptureStatus> = None;
                let mut suspended = false;
                let mut fallback_reason: Option<String> = None;
                let mut serial_retry = false;
                let mut face_seen = false;
                let mut rgb_status = CaptureStatus::Unused;
                let mut ir_status = CaptureStatus::Unused;
                let mut rgb_attempted = false;
                let mut rgb_faceless_since: Option<Instant> = None;
                let mut dark_since: Option<Instant> = None;
                let mut last_face_at = Instant::now();
                let mut last_usable_at = Instant::now();
                let mut frame_budget = VerifyFrameBudget::default();
                let mut rgb_attention_blocked = false;
                let mut ir_attention_blocked = false;
                let mut attention_hinted = false;

                let mut rgb_success_embed = None;
                let mut ir_success_embed = None;
                let mut rgb_latest_embed = None;
                let mut ir_latest_embed = None;

                macro_rules! hybrid_scores {
                    () => {{
                        let db = db_arc.lock().await;
                        let final_scores = build_hybrid_scores(
                            &db,
                            &username,
                            rgb_threshold,
                            ir_threshold,
                            rgb_success_embed.as_ref().or(rgb_latest_embed.as_ref()),
                            ir_success_embed.as_ref().or(ir_latest_embed.as_ref()),
                        );
                        drop(db);
                        final_scores
                    }};
                }

                macro_rules! emit_verify_with_scores {
                    ($result:expr) => {{
                        let final_scores = hybrid_scores!();
                        let _ = Self::verify_status(&ctxt, $result, final_scores, rgb_status, ir_status).await;
                    }};
                }

                macro_rules! finish_if_auth_passed {
                    () => {{
                        if hybrid_auth_passed(
                            &hybrid_policy,
                            run_rgb,
                            run_ir,
                            rgb_attempted,
                            rgb_status_for_policy(
                                rgb_status,
                                rgb_faceless_since.map_or(Duration::ZERO, |since| since.elapsed()),
                            ),
                            rgb_success_embed.is_some(),
                            ir_success_embed.is_some(),
                        ) {
                            stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                            emit_verify_with_scores!(VerifyResult::VerifyMatch);
                            true
                        } else {
                            false
                        }
                    }};
                }

                loop {
                    tokio::select! {
                        biased;
                        _ = &mut rx => {
                            info!("VerifyStart: cancelled");
                            stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                            // Report the camera as idle, not as a rejection: a cancelled attempt
                            // never decided anything, and a rejection counts toward lockout.
                            let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), CaptureStatus::Unused, CaptureStatus::Unused).await;
                            break;
                        }
                        true = sleep_reaches(&mut sleeping, true) => {
                            info!("VerifyStart: system is suspending, pausing until resume");
                            stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                            suspended = true;
                            break;
                        }
                        _ = tokio::time::sleep_until(verify_deadline(last_face_at, last_usable_at)) => {
                            if let Some(give_up) = verify_give_up(last_face_at.elapsed(), last_usable_at.elapsed()) {
                                info!("VerifyStart: {}", give_up.reason());
                                stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                if falls_back_to_next_system(has_fallback, face_seen, Some(give_up)) {
                                    fallback_reason = Some("No face found".to_string());
                                } else {
                                    let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), rgb_status, ir_status).await;
                                }
                                break;
                            }
                        }
                        msg_opt = result_rx.recv() => {
                            let Some(msg) = msg_opt else {
                                warn!("VerifyStart: all capture threads exited without a result");
                                stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), rgb_status, ir_status).await;
                                break;
                            };
                            if serial_capture && matches!(msg, VerifyMsg::Unavailable(..)) {
                                forget_parallel_capture_failure(&parallel_key);
                            }
                            match msg {
                                VerifyMsg::PhaseStarted(spectrum) => {
                                    if frame_budget.phase_started(spectrum, serial_capture) {
                                        last_face_at = Instant::now();
                                        last_usable_at = Instant::now();
                                        dark_since = None;
                                    }
                                }
                                VerifyMsg::RgbYielded => {
                                    info!("VerifyStart: RGB handed the camera to IR without a match");
                                    last_face_at = Instant::now();
                                    last_usable_at = Instant::now();
                                    dark_since = None;
                                }
                                VerifyMsg::Diagnostic(message) => {
                                    let _ = Self::verify_diagnostic(&ctxt, &message).await;
                                }
                                VerifyMsg::Status(spectrum, status, embed_opt, fps) => {
                                    let has_face = embed_opt.is_some();
                                    match spectrum {
                                        Spectrum::Rgb => {
                                            rgb_status = status;
                                            rgb_attempted = true;
                                            rgb_faceless_since = if status.indicates_face() {
                                                None
                                            } else {
                                                Some(rgb_faceless_since.unwrap_or_else(Instant::now))
                                            };
                                            if let Some(embed) = embed_opt {
                                                rgb_latest_embed = Some(embed);
                                            }
                                        }
                                        Spectrum::Ir => {
                                            ir_status = status;
                                            if let Some(embed) = embed_opt {
                                                ir_latest_embed = Some(embed);
                                            }
                                        }
                                    }

                                    if status.indicates_face() {
                                        last_face_at = Instant::now();
                                        face_seen = true;
                                    }

                                    if has_face {
                                        last_usable_at = Instant::now();
                                        let budget_spent = frame_budget.frame_spent(spectrum, liveness_cfg.effective_max_frames(fps));
                                        let hands_over = budget_spent
                                            && rgb_budget_hands_over_to_ir(&hybrid_policy, run_ir, serial_capture, spectrum);
                                        if hands_over {
                                            rgb_yield.store(true, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        if budget_spent && !hands_over {
                                            stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                            let final_scores = hybrid_scores!();
                                            let matched = final_scores
                                                .iter()
                                                .any(|face| face.3 || face.6);
                                            let gated = final_scores.iter().any(|face| {
                                                (face.3 && rgb_success_embed.is_none())
                                                    || (face.6 && ir_success_embed.is_none())
                                            });
                                            info!(matched, gated, "VerifyStart: frame budget spent");
                                            let diagnostic = if gated && (rgb_attention_blocked || ir_attention_blocked) {
                                                Some(ATTENTION_GATE_DIAGNOSTIC)
                                            } else if gated {
                                                Some(LIVENESS_GATE_DIAGNOSTIC)
                                            } else if matched {
                                                Some(OTHER_CAMERA_NO_MATCH_DIAGNOSTIC)
                                            } else {
                                                None
                                            };
                                            if let Some(diagnostic) = diagnostic {
                                                let _ = Self::verify_diagnostic(&ctxt, diagnostic).await;
                                            }
                                            let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, final_scores, rgb_status, ir_status).await;
                                            break;
                                        }
                                    }

                                    Self::emit_effective_face_status(
                                        &ctxt,
                                        &mut last_emitted_status,
                                        rgb_status,
                                        ir_status,
                                    ).await;

                                    let both_dark = match (run_rgb, run_ir) {
                                        (true, true) => rgb_status == CaptureStatus::TooDark && ir_status == CaptureStatus::TooDark,
                                        (true, false) => rgb_status == CaptureStatus::TooDark,
                                        (false, true) => ir_status == CaptureStatus::TooDark,
                                        (false, false) => false,
                                    };

                                    if both_dark {
                                        let started = *dark_since.get_or_insert_with(Instant::now);
                                        if started.elapsed() >= VERIFY_TOO_DARK_TIMEOUT {
                                            info!(
                                                "VerifyStart: giving up after {}ms of dark frames",
                                                VERIFY_TOO_DARK_TIMEOUT.as_millis()
                                            );
                                            stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                            if falls_back_to_next_system(has_fallback, face_seen, None) {
                                                fallback_reason = Some("The camera image is too dark".to_string());
                                            } else {
                                                let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), rgb_status, ir_status).await;
                                            }
                                            break;
                                        }
                                    } else {
                                        dark_since = None;
                                    }

                                    if let Some(give_up) = verify_give_up(last_face_at.elapsed(), last_usable_at.elapsed()) {
                                        info!("VerifyStart: {}", give_up.reason());
                                        stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                        if falls_back_to_next_system(has_fallback, face_seen, Some(give_up)) {
                                            fallback_reason = Some("No face found".to_string());
                                        } else {
                                            let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), rgb_status, ir_status).await;
                                        }
                                        break;
                                    }

                                    if finish_if_auth_passed!() {
                                        break;
                                    }
                                }
                                VerifyMsg::Success(spectrum, embedding) => {
                                    match spectrum {
                                        Spectrum::Rgb => {
                                            rgb_success_embed = Some(embedding);
                                            rgb_attempted = true;
                                        }
                                        Spectrum::Ir => ir_success_embed = Some(embedding),
                                    }

                                    if finish_if_auth_passed!() {
                                        break;
                                    }
                                }
                                VerifyMsg::Duress(spectrum) => {
                                    stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                    info!(?spectrum, "Duress signal held; locking face authentication for {} until a password login", username);
                                    if let Err(e) = duress_lockout.lock(&username) {
                                        error!("Failed to persist the duress lockout, holding it in memory: {e}");
                                    }
                                    let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), rgb_status, ir_status).await;
                                    break;
                                }
                                VerifyMsg::DuressHeld(spectrum, fps) => {
                                    frame_budget.duress_frame_held(spectrum, duress_cfg.effective_hold_frames(fps));
                                }
                                VerifyMsg::AttentionBlocked(spectrum, blocked) => {
                                    match spectrum {
                                        Spectrum::Rgb => rgb_attention_blocked = blocked,
                                        Spectrum::Ir => ir_attention_blocked = blocked,
                                    }
                                    if blocked && !attention_hinted {
                                        attention_hinted = true;
                                        let _ = Self::verify_diagnostic(&ctxt, ATTENTION_HELD_DIAGNOSTIC).await;
                                    }
                                }
                                VerifyMsg::Unavailable(spectrum, reason)
                                    if retries_serially(serial_capture, run_rgb, run_ir, &reason) =>
                                {
                                    warn!(?spectrum, "VerifyStart: {reason}; retrying with one camera at a time");
                                    remember_parallel_capture_failure(&parallel_key);
                                    stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                    serial_retry = true;
                                    break;
                                }
                                VerifyMsg::Unavailable(Spectrum::Rgb, reason)
                                    if run_rgb && ir_continues_without_rgb(&hybrid_policy, run_ir) =>
                                {
                                    warn!("VerifyStart: {reason}; continuing with IR only");
                                    let _ = Self::verify_diagnostic(&ctxt, &format!("{reason}; continuing with the IR camera")).await;
                                    run_rgb = false;
                                    rgb_status = CaptureStatus::Unused;
                                    if finish_if_auth_passed!() {
                                        break;
                                    }
                                }
                                VerifyMsg::Unavailable(Spectrum::Ir, reason)
                                    if run_ir
                                        && rgb_verifies_without_ir(&hybrid_policy, run_rgb)
                                        && !rgb_phase_done.load(std::sync::atomic::Ordering::Relaxed) =>
                                {
                                    warn!("VerifyStart: {reason}; continuing with RGB only");
                                    let _ = Self::verify_diagnostic(&ctxt, &format!("{reason}; continuing with the RGB camera")).await;
                                    run_ir = false;
                                    ir_status = CaptureStatus::Unused;
                                    if finish_if_auth_passed!() {
                                        break;
                                    }
                                }
                                VerifyMsg::Unavailable(_, reason)
                                    if falls_back_to_next_system(has_fallback, face_seen, None) =>
                                {
                                    warn!("VerifyStart: {reason}");
                                    stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                    fallback_reason = Some(reason);
                                    break;
                                }
                                VerifyMsg::Error(e) | VerifyMsg::Unavailable(_, e) => {
                                    error!("VerifyStart loop error: {e}");
                                    stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                    // The verdict alone reads as a face that was not found.
                                    let _ = Self::verify_diagnostic(&ctxt, &e).await;
                                    // Idle, not rejected: the run broke off instead of deciding, and
                                    // a hardware failure must not count against the lockout budget.
                                    let _ = Self::verify_status(&ctxt, VerifyResult::VerifyNoMatch, Vec::new(), CaptureStatus::Unused, CaptureStatus::Unused).await;
                                    break;
                                }
                            }
                        }
                    }
                }

                // A producer may be blocked in blocking_send when cancellation wins.
                // Closing the receiver releases it so joining cannot deadlock.
                drop(result_rx);
                let _ = tokio::task::spawn_blocking(move || {
                    if let Some(t) = rgb_thread {
                        let _ = t.join();
                    }
                    if let Some(t) = ir_thread {
                        let _ = t.join();
                    }
                })
                .await;

                if serial_retry {
                    delay = Duration::ZERO;
                    continue;
                }
                if let Some(reason) = fallback_reason {
                    system_index += 1;
                    info!(camera_system = system_index, "VerifyStart: {reason}; trying the next camera system");
                    let _ = Self::verify_diagnostic(&ctxt, &format!("{reason}; trying the next camera")).await;
                    delay = Duration::ZERO;
                    continue;
                }
                if !suspended {
                    break;
                }
                system_index = 0;
                held = true;
                delay = Duration::from_millis(config.auth.resume_grace_ms);
            }
            drop(config);
        });

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gaze_core::dbus::CaptureStatus;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_optional_model_fetch_runs_once_and_a_failed_one_is_not_awaited() {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        let slot: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
        let rt = tokio::runtime::Handle::current();
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let calls = Arc::new(AtomicU64::new(0));
        let first_calls = calls.clone();
        start_optional_model_fetch(&rt, &RUNNING, slot.clone(), "test", move || {
            first_calls.fetch_add(1, Ordering::SeqCst);
            gate.recv().ok();
            Ok(7)
        });
        let second_calls = calls.clone();
        start_optional_model_fetch(&rt, &RUNNING, slot.clone(), "test", move || {
            second_calls.fetch_add(1, Ordering::SeqCst);
            Ok(8)
        });
        release.send(()).unwrap();
        optional_model_ready(slot.clone(), &RUNNING).await;
        assert_eq!(*slot.lock().await, Some(7));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        static FAILING: AtomicBool = AtomicBool::new(false);
        let empty: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
        start_optional_model_fetch(&rt, &FAILING, empty.clone(), "test", || {
            Err(anyhow::anyhow!("offline"))
        });
        let started = Instant::now();
        optional_model_ready(empty.clone(), &FAILING).await;
        assert!(started.elapsed() < OPTIONAL_MODEL_WAIT);
        assert!(empty.lock().await.is_none());
    }

    #[test]
    fn duress_hold_frames_do_not_spend_the_liveness_budget() {
        let mut budget = VerifyFrameBudget::default();
        for _ in 0..10 {
            assert!(!budget.frame_spent(Spectrum::Rgb, 2));
            budget.duress_frame_held(Spectrum::Rgb, 10);
        }
        assert!(!budget.frame_spent(Spectrum::Rgb, 2));
        budget.duress_frame_held(Spectrum::Rgb, 10);
        assert!(!budget.frame_spent(Spectrum::Rgb, 2));
        assert!(budget.frame_spent(Spectrum::Rgb, 2));
    }

    fn test_face_data(yaw: f32, pitch: f32) -> FaceData {
        FaceData {
            embedding: ndarray::Array1::zeros(0),
            liveness_frame: None,
            frame_size: (300, 300),
            bbox: [0.0, 0.0, 300.0, 300.0],
            kpss: ndarray::Array3::zeros((1, 5, 2)),
            yaw,
            pitch,
        }
    }

    #[test]
    fn attention_check_rejects_turned_head_and_fails_closed_without_eye_state() {
        let empty_eye_state: Mutex<Option<EyeStateClassifier>> = Mutex::new(None);
        let turned = test_face_data(0.40, 0.5);
        assert!(!frame_is_attentive(&empty_eye_state, &turned, None).unwrap());
        let unknown_pose = test_face_data(f32::NAN, f32::NAN);
        assert!(!frame_is_attentive(&empty_eye_state, &unknown_pose, None).unwrap());

        let straight = test_face_data(0.0, 0.5);
        assert!(frame_is_attentive(&empty_eye_state, &straight, None).is_err());
        assert!(frame_is_attentive(&empty_eye_state, &straight, Some([0.1, 0.2])).unwrap());
        // Rejects moderate closed-eye probabilities (>= 0.5) even below the 0.9 duress threshold.
        assert!(!frame_is_attentive(&empty_eye_state, &straight, Some([0.65, 0.2])).unwrap());
        assert!(!frame_is_attentive(&empty_eye_state, &straight, Some([0.95, 0.1])).unwrap());
    }

    #[test]
    fn attention_needs_consecutive_attentive_frames() {
        let mut attention = AttentionTracker::default();
        for _ in 1..ATTENTION_REQUIRED_FRAMES {
            assert!(!attention.observe(true));
        }
        assert!(!attention.observe(false));
        for _ in 1..ATTENTION_REQUIRED_FRAMES {
            assert!(!attention.observe(true));
        }
        assert!(attention.observe(true));
        assert!(attention.observe(true));
        assert!(!attention.observe(false));
    }

    #[test]
    fn duress_refunds_stay_per_camera_and_reset_with_the_phase() {
        let mut budget = VerifyFrameBudget::default();
        assert!(!budget.frame_spent(Spectrum::Ir, 1));
        budget.duress_frame_held(Spectrum::Rgb, 5);
        assert!(budget.frame_spent(Spectrum::Ir, 1));

        assert!(!budget.frame_spent(Spectrum::Rgb, 1));
        budget.duress_frame_held(Spectrum::Rgb, 1);
        assert!(!budget.phase_started(Spectrum::Rgb, false));
        assert!(!budget.frame_spent(Spectrum::Rgb, 1));
        budget.duress_frame_held(Spectrum::Rgb, 1);
        assert!(!budget.frame_spent(Spectrum::Rgb, 1));
        assert!(budget.frame_spent(Spectrum::Rgb, 1));
    }

    #[test]
    fn parallel_cameras_have_independent_frame_budgets() {
        let mut budget = VerifyFrameBudget::default();
        for _ in 0..60 {
            assert!(!budget.frame_spent(Spectrum::Rgb, 60));
            assert!(!budget.frame_spent(Spectrum::Ir, 60));
        }
        assert!(budget.frame_spent(Spectrum::Rgb, 60));
        assert!(budget.frame_spent(Spectrum::Ir, 60));
    }

    #[test]
    fn late_rgb_start_preserves_ir_frames_and_shared_deadlines() {
        let mut budget = VerifyFrameBudget::default();
        for _ in 0..60 {
            assert!(!budget.frame_spent(Spectrum::Ir, 60));
        }
        assert!(!budget.phase_started(Spectrum::Rgb, false));
        assert!(budget.frame_spent(Spectrum::Ir, 60));
        assert!(!budget.frame_spent(Spectrum::Rgb, 60));
    }

    #[test]
    fn late_ir_start_preserves_rgb_frames_and_shared_deadlines() {
        let mut budget = VerifyFrameBudget::default();
        assert!(!budget.frame_spent(Spectrum::Rgb, 1));
        assert!(!budget.phase_started(Spectrum::Ir, false));
        assert!(budget.frame_spent(Spectrum::Rgb, 1));
    }

    #[test]
    fn serial_handoff_refreshes_deadlines_and_only_the_new_phase_budget() {
        let mut budget = VerifyFrameBudget::default();
        assert!(!budget.frame_spent(Spectrum::Rgb, 1));
        assert!(!budget.frame_spent(Spectrum::Ir, 1));
        assert!(budget.phase_started(Spectrum::Ir, true));
        assert!(!budget.frame_spent(Spectrum::Ir, 1));
        assert!(budget.frame_spent(Spectrum::Rgb, 1));
    }

    #[test]
    fn each_camera_uses_its_own_fps_adjusted_limit() {
        let mut budget = VerifyFrameBudget::default();
        for _ in 0..30 {
            assert!(!budget.frame_spent(Spectrum::Rgb, 30));
            assert!(!budget.frame_spent(Spectrum::Ir, 60));
            assert!(!budget.frame_spent(Spectrum::Ir, 60));
        }
        assert!(budget.frame_spent(Spectrum::Rgb, 30));
        assert!(budget.frame_spent(Spectrum::Ir, 60));
    }

    #[test]
    fn watchdog_deadline_is_the_earlier_timeout_and_gives_up_there() {
        use super::{
            VERIFY_NO_FACE_TIMEOUT, VERIFY_NO_USABLE_TIMEOUT, VerifyGiveUp, verify_deadline,
            verify_give_up,
        };
        use std::time::Instant;

        let now = Instant::now();
        let deadline = verify_deadline(now, now).into_std();
        assert_eq!(
            deadline,
            now + VERIFY_NO_FACE_TIMEOUT.min(VERIFY_NO_USABLE_TIMEOUT)
        );
        assert!(verify_give_up(deadline - now, deadline - now).is_some());

        let usable_long_ago = now - VERIFY_NO_USABLE_TIMEOUT;
        assert_eq!(verify_deadline(now, usable_long_ago).into_std(), now);
        assert_eq!(
            verify_give_up(std::time::Duration::ZERO, VERIFY_NO_USABLE_TIMEOUT),
            Some(VerifyGiveUp::NoUsableFrame)
        );
    }

    #[test]
    fn only_a_missing_face_moves_on_to_the_next_camera_system() {
        use super::{VerifyGiveUp, falls_back_to_next_system};

        assert!(falls_back_to_next_system(
            true,
            false,
            Some(VerifyGiveUp::NoFace)
        ));
        assert!(falls_back_to_next_system(true, false, None));
        assert!(!falls_back_to_next_system(
            true,
            false,
            Some(VerifyGiveUp::NoUsableFrame)
        ));
        assert!(!falls_back_to_next_system(
            false,
            false,
            Some(VerifyGiveUp::NoFace)
        ));
        assert!(!falls_back_to_next_system(false, false, None));
    }

    #[test]
    fn a_face_seen_on_one_camera_system_never_earns_a_second_attempt() {
        use super::{VerifyGiveUp, falls_back_to_next_system};

        assert!(!falls_back_to_next_system(
            true,
            true,
            Some(VerifyGiveUp::NoFace)
        ));
        assert!(!falls_back_to_next_system(true, true, None));
    }

    #[test]
    fn a_camera_system_gives_up_on_a_missing_face_within_its_client_budget() {
        use super::{VERIFY_NO_FACE_TIMEOUT, VERIFY_SERIAL_RGB_BUDGET};

        assert!(
            VERIFY_SERIAL_RGB_BUDGET + VERIFY_NO_FACE_TIMEOUT
                < gaze_core::config::CAMERA_FALLBACK_BUDGET
        );
    }

    #[test]
    fn a_warming_camera_still_reports_dark_before_the_no_face_deadline() {
        use super::{RgbWarmupGate, VERIFY_NO_FACE_TIMEOUT, VERIFY_TOO_DARK_TIMEOUT};

        assert!(RgbWarmupGate::WARMUP + VERIFY_TOO_DARK_TIMEOUT < VERIFY_NO_FACE_TIMEOUT);
    }

    #[test]
    fn a_faceless_rgb_camera_hands_over_to_ir_before_the_no_face_deadline() {
        use super::{RgbWarmupGate, VERIFY_NO_FACE_TIMEOUT, VERIFY_RGB_FACELESS_GRACE};

        assert!(RgbWarmupGate::WARMUP + VERIFY_RGB_FACELESS_GRACE < VERIFY_NO_FACE_TIMEOUT);
    }

    // A backstop that fired first would report a timeout for a run the daemon had already decided.
    #[test]
    fn every_daemon_deadline_lands_inside_the_client_backstop() {
        use super::{VERIFY_NO_FACE_TIMEOUT, VERIFY_NO_USABLE_TIMEOUT, VERIFY_TOO_DARK_TIMEOUT};

        let backstop = gaze_core::dbus::VERIFY_CLIENT_TIMEOUT;
        for deadline in [
            VERIFY_NO_FACE_TIMEOUT,
            VERIFY_NO_USABLE_TIMEOUT,
            VERIFY_TOO_DARK_TIMEOUT,
        ] {
            assert!(
                deadline < backstop,
                "{deadline:?} must fire before {backstop:?}"
            );
        }

        let mut config = gaze_core::config::Config::default();
        config.liveness.max_seconds = gaze_core::config::MAX_LIVENESS_MAX_SECONDS;
        assert!(
            gaze_core::dbus::verify_client_timeout(&config).as_secs_f64()
                > config.liveness.max_seconds
        );
    }

    // Before the usable deadline existed this case ran forever.
    #[test]
    fn a_face_that_never_becomes_usable_still_hits_a_deadline() {
        use super::{VERIFY_NO_USABLE_TIMEOUT, VerifyGiveUp, verify_give_up};

        let never_stale = std::time::Duration::ZERO;
        assert_eq!(verify_give_up(never_stale, never_stale), None);
        assert_eq!(
            verify_give_up(never_stale, VERIFY_NO_USABLE_TIMEOUT),
            Some(VerifyGiveUp::NoUsableFrame)
        );
    }

    #[test]
    fn a_vanished_face_still_reports_the_no_face_deadline_first() {
        use super::{
            VERIFY_NO_FACE_TIMEOUT, VERIFY_NO_USABLE_TIMEOUT, VerifyGiveUp, verify_give_up,
        };

        assert_eq!(
            verify_give_up(VERIFY_NO_FACE_TIMEOUT, VERIFY_NO_USABLE_TIMEOUT),
            Some(VerifyGiveUp::NoFace)
        );
        assert_eq!(
            verify_give_up(VERIFY_NO_FACE_TIMEOUT, std::time::Duration::ZERO),
            Some(VerifyGiveUp::NoFace)
        );
    }

    // Every status that counts as a face but carries no embedding relies on the usable deadline.
    #[test]
    fn framing_hints_and_ready_count_as_a_face_without_being_usable() {
        for status in [
            CaptureStatus::Clipped,
            CaptureStatus::NotCentered,
            CaptureStatus::TooFar,
            CaptureStatus::TooClose,
            CaptureStatus::Ready,
        ] {
            assert!(
                status.indicates_face(),
                "{status:?} refreshes the no-face deadline"
            );
            assert_ne!(
                status,
                CaptureStatus::Usable,
                "{status:?} never reaches the embedding path in process_frame_sync"
            );
        }
    }

    #[test]
    fn a_stalled_capture_stream_still_reaches_the_no_face_deadline() {
        use super::verify_deadline;

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (_retained_tx, mut rx) = tokio::sync::mpsc::channel::<u32>(10);
            let anchor = std::time::Instant::now()
                - (super::VERIFY_NO_FACE_TIMEOUT - std::time::Duration::from_millis(300));
            let started = std::time::Instant::now();
            let mut gave_up = false;

            loop {
                tokio::select! {
                    _ = tokio::time::sleep_until(verify_deadline(anchor, anchor)) => {
                        gave_up = true;
                        break;
                    }
                    msg = rx.recv() => {
                        if msg.is_none() {
                            break;
                        }
                    }
                }
            }

            assert!(gave_up);
            assert!(started.elapsed() >= std::time::Duration::from_millis(250));
            assert!(started.elapsed() < std::time::Duration::from_secs(2));
        });
    }

    #[test]
    fn liveness_crop_excludes_square_padding_bars() {
        use super::{FaceData, crop_liveness_face};
        use opencv::core::{CV_8UC3, Mat, Scalar};

        let frame = Mat::new_rows_cols_with_default(480, 640, CV_8UC3, Scalar::all(255.0)).unwrap();
        let padded = gaze_vision::detect::FaceDetector::pad_to_square(&frame).unwrap();

        let data = FaceData {
            embedding: ndarray::Array1::zeros(512),
            liveness_frame: Some(padded),
            frame_size: (640, 480),
            // The 2.7x crop margin around this bbox reaches both padding bars.
            bbox: [220.0, 200.0, 420.0, 440.0],
            kpss: ndarray::Array3::zeros((1, 5, 2)),
            yaw: 0.0,
            pitch: 0.0,
        };

        let crop = crop_liveness_face(&data).unwrap();
        assert!(
            crop.pixels().all(|p| p.0 == [255, 255, 255]),
            "liveness crop must not contain padding pixels"
        );
    }

    #[test]
    fn authentication_starts_only_streams_with_a_camera_and_matching_templates() {
        assert_eq!(
            auth_streams("primary", "/dev/video2", true, true),
            (true, true)
        );
        assert_eq!(
            auth_streams("primary", "/dev/video2", true, false),
            (true, false)
        );
        assert_eq!(
            auth_streams("primary", "/dev/video2", false, true),
            (false, true)
        );
        assert_eq!(auth_streams("", "/dev/video2", true, true), (false, true));
        assert_eq!(auth_streams("primary", "", true, true), (true, false));
        assert_eq!(auth_streams("", "", true, true), (false, false));
    }

    #[test]
    fn independent_camera_functions_capture_both_spectra_at_once() {
        assert!(!ir_waits_for_rgb(true, false));
        assert!(!rgb_yields_camera_on_budget(true, false));
    }

    #[test]
    fn a_parallel_stream_failure_retries_one_camera_at_a_time() {
        let busy =
            "IR Camera open error: The camera is already in use by another program (/dev/video2)";
        assert!(retries_serially(false, true, true, busy));
        assert!(retries_serially(
            false,
            true,
            true,
            "IR camera stream stopped unexpectedly"
        ));
        assert!(!retries_serially(true, true, true, busy));
        assert!(!retries_serially(false, true, false, busy));
        assert!(!retries_serially(
            false,
            true,
            true,
            "RGB Camera open error: camera \"usb:1:2\" is not connected"
        ));
    }

    #[test]
    fn a_failed_parallel_pair_stays_serial() {
        let key = "test-pair|/dev/video9";
        assert!(!parallel_capture_failed(key));
        remember_parallel_capture_failure(key);
        remember_parallel_capture_failure(key);
        assert!(parallel_capture_failed(key));
        assert!(!parallel_capture_failed("other-pair|/dev/video9"));
    }

    #[test]
    fn a_pair_captures_in_parallel_again_once_its_failure_is_forgotten() {
        let key = "busy-pair|/dev/video9";
        let other = "broken-pair|/dev/video9";
        remember_parallel_capture_failure(key);
        remember_parallel_capture_failure(other);
        forget_parallel_capture_failure(key);
        assert!(!parallel_capture_failed(key));
        assert!(parallel_capture_failed(other));
    }

    #[test]
    fn a_spent_rgb_budget_hands_over_only_where_ir_alone_can_pass() {
        assert!(rgb_budget_hands_over_to_ir("or", true, true, Spectrum::Rgb));
        assert!(!rgb_budget_hands_over_to_ir("or", true, true, Spectrum::Ir));
        assert!(!rgb_budget_hands_over_to_ir(
            "or",
            true,
            false,
            Spectrum::Rgb
        ));
        assert!(!rgb_budget_hands_over_to_ir(
            "or",
            false,
            true,
            Spectrum::Rgb
        ));
        for policy in ["and", "fallback_on_dark", "default", ""] {
            assert!(!rgb_budget_hands_over_to_ir(
                policy,
                true,
                true,
                Spectrum::Rgb
            ));
        }
    }

    #[test]
    fn a_shared_camera_function_still_serializes_the_two_phases() {
        assert!(ir_waits_for_rgb(true, true));
        assert!(rgb_yields_camera_on_budget(true, true));
    }

    #[test]
    fn a_lone_spectrum_never_waits_on_the_other() {
        for serial_capture in [true, false] {
            assert!(!ir_waits_for_rgb(false, serial_capture), "{serial_capture}");
            assert!(
                !rgb_yields_camera_on_budget(false, serial_capture),
                "{serial_capture}"
            );
        }
    }

    #[test]
    fn parallel_capture_does_not_weaken_the_and_policy() {
        for (rgb_success, ir_success) in [(true, false), (false, true), (false, false)] {
            assert!(
                !hybrid_auth_passed(
                    "and",
                    true,
                    true,
                    true,
                    CaptureStatus::Usable,
                    rgb_success,
                    ir_success
                ),
                "{rgb_success} {ir_success}"
            );
        }
        assert!(hybrid_auth_passed(
            "and",
            true,
            true,
            true,
            CaptureStatus::Usable,
            true,
            true
        ));
    }

    #[test]
    fn parallel_capture_keeps_rgb_latching_on_dark_for_the_fallback_policy() {
        assert!(should_yield_rgb_to_ir(
            "fallback_on_dark",
            true,
            false,
            false,
            CaptureStatus::TooDark
        ));
        assert!(hybrid_auth_passed(
            "fallback_on_dark",
            true,
            true,
            true,
            CaptureStatus::TooDark,
            false,
            true
        ));
    }

    #[test]
    fn an_unavailable_rgb_camera_hands_auth_to_ir_unless_both_are_required() {
        for policy in ["or", "fallback_on_dark", "default"] {
            assert!(ir_continues_without_rgb(policy, true), "{policy}");
            assert!(hybrid_auth_passed(
                policy,
                false,
                true,
                false,
                CaptureStatus::Unused,
                false,
                true
            ));
        }
        assert!(!ir_continues_without_rgb("and", true));
        assert!(!ir_continues_without_rgb("fallback_on_dark", false));
    }

    #[test]
    fn a_disconnected_ir_camera_still_enrolls_rgb_unless_both_are_required() {
        for policy in ["or", "fallback_on_dark", "default"] {
            assert!(rgb_continues_without_ir(policy, true), "{policy}");
        }
        assert!(!rgb_continues_without_ir("and", true));
        assert!(!rgb_continues_without_ir("fallback_on_dark", false));
    }

    #[test]
    fn a_disconnected_ir_camera_hands_verify_to_rgb_only_under_or() {
        assert!(rgb_verifies_without_ir("or", true));
        assert!(hybrid_auth_passed(
            "or",
            true,
            false,
            true,
            CaptureStatus::Ready,
            true,
            false
        ));
        for policy in ["fallback_on_dark", "default", "", "and"] {
            assert!(!rgb_verifies_without_ir(policy, true), "{policy}");
        }
        assert!(!rgb_verifies_without_ir("or", false));
    }

    #[test]
    fn and_policy_refuses_to_degrade_to_one_spectrum() {
        let (run_rgb, run_ir) = auth_streams("primary", "/dev/video2", true, false);
        assert!(and_policy_unsatisfiable(
            "and",
            "primary",
            "/dev/video2",
            run_rgb,
            run_ir
        ));

        let (run_rgb, run_ir) = auth_streams("primary", "/dev/video2", false, true);
        assert!(and_policy_unsatisfiable(
            "and",
            "primary",
            "/dev/video2",
            run_rgb,
            run_ir
        ));
    }

    #[test]
    fn and_policy_is_satisfiable_with_both_spectra_enrolled() {
        let (run_rgb, run_ir) = auth_streams("primary", "/dev/video2", true, true);
        assert!(!and_policy_unsatisfiable(
            "and",
            "primary",
            "/dev/video2",
            run_rgb,
            run_ir
        ));
    }

    #[test]
    fn single_camera_hosts_are_not_blocked_by_the_and_policy() {
        let (run_rgb, run_ir) = auth_streams("primary", "", true, false);
        assert!(!and_policy_unsatisfiable(
            "and", "primary", "", run_rgb, run_ir
        ));

        let (run_rgb, run_ir) = auth_streams("", "/dev/video2", false, true);
        assert!(!and_policy_unsatisfiable(
            "and",
            "",
            "/dev/video2",
            run_rgb,
            run_ir
        ));
    }

    #[test]
    fn other_policies_still_allow_a_single_spectrum() {
        for policy in ["or", "fallback_on_dark", "default", ""] {
            let (run_rgb, run_ir) = auth_streams("primary", "/dev/video2", true, false);
            assert!(
                !and_policy_unsatisfiable(policy, "primary", "/dev/video2", run_rgb, run_ir),
                "{policy}"
            );
        }
    }

    #[test]
    fn hybrid_or_and_policies_require_the_configured_successes() {
        for rgb_status in [CaptureStatus::Usable, CaptureStatus::TooDark] {
            assert!(hybrid_auth_passed(
                "or", true, true, true, rgb_status, true, false
            ));
            assert!(hybrid_auth_passed(
                "or", true, true, true, rgb_status, false, true
            ));
            assert!(!hybrid_auth_passed(
                "and", true, true, true, rgb_status, true, false
            ));
            assert!(hybrid_auth_passed(
                "and", true, true, true, rgb_status, true, true
            ));
        }
    }

    #[test]
    fn hybrid_fallback_uses_ir_only_after_rgb_is_unavailable() {
        assert!(!hybrid_auth_passed(
            "fallback",
            true,
            true,
            false,
            CaptureStatus::Unused,
            false,
            true
        ));
        assert!(hybrid_auth_passed(
            "fallback",
            true,
            true,
            true,
            CaptureStatus::TooDark,
            false,
            true
        ));
        assert!(!hybrid_auth_passed(
            "fallback",
            true,
            true,
            true,
            CaptureStatus::NoFace,
            false,
            true
        ));
        assert!(!hybrid_auth_passed(
            "fallback",
            true,
            true,
            true,
            CaptureStatus::Usable,
            false,
            true
        ));
    }

    #[test]
    fn rgb_that_stays_faceless_counts_as_too_dark() {
        use super::VERIFY_RGB_FACELESS_GRACE;
        use std::time::Duration;

        let short = VERIFY_RGB_FACELESS_GRACE - Duration::from_millis(1);
        assert_eq!(
            rgb_status_for_policy(CaptureStatus::NoFace, Duration::ZERO),
            CaptureStatus::NoFace
        );
        assert_eq!(
            rgb_status_for_policy(CaptureStatus::NoFace, short),
            CaptureStatus::NoFace
        );
        assert_eq!(
            rgb_status_for_policy(CaptureStatus::NoFace, VERIFY_RGB_FACELESS_GRACE),
            CaptureStatus::TooDark
        );
        for status in [
            CaptureStatus::Usable,
            CaptureStatus::Ready,
            CaptureStatus::Clipped,
            CaptureStatus::NotCentered,
            CaptureStatus::Unused,
        ] {
            assert_eq!(
                rgb_status_for_policy(status, Duration::from_secs(60)),
                status,
                "{status:?}"
            );
        }
    }

    #[test]
    fn fallback_policy_accepts_ir_alone_once_rgb_stays_faceless() {
        use super::VERIFY_RGB_FACELESS_GRACE;
        use std::time::Duration;

        let faceless = rgb_status_for_policy(CaptureStatus::NoFace, VERIFY_RGB_FACELESS_GRACE);
        let fresh = rgb_status_for_policy(CaptureStatus::NoFace, Duration::ZERO);
        let unmatched_face = rgb_status_for_policy(CaptureStatus::Usable, Duration::from_secs(60));
        for policy in ["fallback_on_dark", "default", ""] {
            assert!(
                hybrid_auth_passed(policy, true, true, true, faceless, false, true),
                "{policy}"
            );
            assert!(
                !hybrid_auth_passed(policy, true, true, true, fresh, false, true),
                "{policy}"
            );
            assert!(
                !hybrid_auth_passed(policy, true, true, true, unmatched_face, false, true),
                "{policy}"
            );
            assert!(
                !hybrid_auth_passed(policy, true, true, true, faceless, false, false),
                "{policy}"
            );
        }
        assert!(!hybrid_auth_passed(
            "and", true, true, true, faceless, false, true
        ));
    }

    #[test]
    fn hybrid_fallback_yields_settled_dark_rgb_to_ir() {
        for policy in ["fallback_on_dark", "default", ""] {
            for (serial, lit) in [(true, true), (true, false), (false, true), (false, false)] {
                assert!(
                    should_yield_rgb_to_ir(policy, true, serial, lit, CaptureStatus::TooDark),
                    "{policy} {serial} {lit}"
                );
            }
        }
        for policy in ["fallback_on_dark", "or", "and"] {
            assert!(
                !should_yield_rgb_to_ir(policy, false, true, false, CaptureStatus::TooDark),
                "{policy}"
            );
            assert!(
                !should_yield_rgb_to_ir(policy, true, true, false, CaptureStatus::NoFace),
                "{policy}"
            );
        }
        for (serial, lit) in [(true, true), (true, false), (false, true), (false, false)] {
            assert!(
                !should_yield_rgb_to_ir("and", true, serial, lit, CaptureStatus::TooDark),
                "{serial} {lit}"
            );
        }
    }

    #[test]
    fn or_policy_yields_only_a_serial_rgb_camera_that_was_never_lit() {
        let dark = CaptureStatus::TooDark;
        assert!(should_yield_rgb_to_ir("or", true, true, false, dark));
        assert!(!should_yield_rgb_to_ir("or", true, true, true, dark));
        assert!(!should_yield_rgb_to_ir("or", true, false, false, dark));
    }

    #[test]
    fn single_spectrum_authentication_ignores_the_other_result() {
        assert!(hybrid_auth_passed(
            "and",
            true,
            false,
            true,
            CaptureStatus::Usable,
            true,
            false
        ));
        assert!(hybrid_auth_passed(
            "and",
            false,
            true,
            false,
            CaptureStatus::Unused,
            false,
            true
        ));
        assert!(!hybrid_auth_passed(
            "or",
            false,
            false,
            false,
            CaptureStatus::Unused,
            true,
            true
        ));
    }
}
