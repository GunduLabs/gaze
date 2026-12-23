// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use console::{Term, style};
use dialoguer::{Confirm, Input, Select, theme::ColorfulTheme};
use gaze_core::config::{
    AuthConfig, CameraSources, Config, DEFAULT_SECURITY_THRESHOLD, HYBRID_POLICY_OPTIONS,
    INFERENCE_DEVICE_OPTIONS, MAX_AUTH_DELAY_MS, MAX_ENROLLMENT_FACE_SIZE_RATIO,
    MAX_LIVENESS_MAX_SECONDS, MAX_LIVENESS_THRESHOLD, MAX_SECURITY_THRESHOLD,
    MIN_ENROLLMENT_FACE_SIZE_RATIO, MIN_LIVENESS_MAX_SECONDS, MIN_LIVENESS_THRESHOLD,
    MIN_SECURITY_THRESHOLD, MODEL_QUALITY_OPTIONS, START_DELAY_SCOPE_LABELS, SecurityLevel,
};
use gaze_core::dbus::{GazeProxy, apply_config_to_daemon, apply_config_with_keyring_to_daemon};
use gaze_vision::camera::CameraChoice;

use crate::output::PlainOutput;
use crate::{get_current_user, keyring};
use std::collections::{BTreeMap, BTreeSet};
use toml_edit::TableLike;

pub fn config_show_text(config: &Config) -> anyhow::Result<String> {
    Ok(format!(
        "{}\n# Resolved values\n\
         # security: detector = {}, recognizer = {}, rgb_threshold = {:.2}, ir_threshold = {:.2}, hybrid_policy = {}\n\
         # cameras.parallel_capture = {}\n\
         # auth.start_delay_scope = {}\n",
        config.resolved_view().to_toml()?.trim_end(),
        config.security.detector(),
        config.security.recognizer(),
        config.security.rgb_threshold(),
        config.security.ir_threshold(),
        config.security.hybrid_policy(),
        config.cameras.parallel_capture(),
        config.auth.start_delay_scope()
    ))
}

fn ensure_configured_source_listed(options: &mut Vec<CameraChoice>, configured: &str) {
    let configured = configured.trim();
    if configured.is_empty() {
        return;
    }
    match gaze_vision::camera::find_source(options, configured) {
        Some(index) => options[index].target = configured.to_string(),
        None => options.push(CameraChoice::new(
            format!("{configured} (configured)"),
            configured,
        )),
    }
}

fn prompt_security_threshold(
    theme: &ColorfulTheme,
    spectrum: &str,
    default: f64,
) -> anyhow::Result<f64> {
    let value = Input::<String>::with_theme(theme)
        .with_prompt(format!(
            "Custom {spectrum} threshold ({MIN_SECURITY_THRESHOLD} - {MAX_SECURITY_THRESHOLD})"
        ))
        .default(default.to_string())
        .validate_with(|input: &String| match input.trim().parse::<f64>() {
            Ok(value)
                if value.is_finite()
                    && (MIN_SECURITY_THRESHOLD..=MAX_SECURITY_THRESHOLD).contains(&value) =>
            {
                Ok(())
            }
            Ok(_) => Err(format!(
                "must be between {MIN_SECURITY_THRESHOLD} and {MAX_SECURITY_THRESHOLD}"
            )),
            Err(_) => Err("must be a number".to_string()),
        })
        .interact_text()?
        .trim()
        .parse::<f64>()
        .unwrap_or(DEFAULT_SECURITY_THRESHOLD);
    Ok(value)
}

pub fn change_summary(before: &Config, after: &Config) -> anyhow::Result<Vec<String>> {
    fn flatten(prefix: &str, table: &dyn TableLike, fields: &mut BTreeMap<String, String>) {
        for (key, item) in table.iter() {
            let path = if prefix.is_empty() {
                key.to_string()
            } else {
                format!("{prefix}.{key}")
            };
            match item.as_table_like() {
                Some(child) => flatten(&path, child, fields),
                None => {
                    fields.insert(path, item.to_string().trim().to_string());
                }
            }
        }
    }
    fn fields(config: &Config) -> anyhow::Result<BTreeMap<String, String>> {
        let mut fields = BTreeMap::new();
        flatten(
            "",
            toml_edit::ser::to_document(config)?.as_table(),
            &mut fields,
        );
        Ok(fields)
    }
    let old = fields(before)?;
    let new = fields(after)?;
    let keys: BTreeSet<_> = old.keys().chain(new.keys()).collect();
    Ok(keys
        .into_iter()
        .filter(|key| old.get(*key) != new.get(*key))
        .map(|key| {
            format!(
                "{key}: {} → {}",
                old.get(key).map(String::as_str).unwrap_or("default"),
                new.get(key).map(String::as_str).unwrap_or("default")
            )
        })
        .collect())
}

pub fn print_apply_notes(before: &Config, after: &Config) -> std::io::Result<()> {
    let term = PlainOutput::stdout();
    if before.security.recognizer() != after.security.recognizer() {
        term.write_line(
            "After applying this model change, re-enroll existing profiles with gaze refine-face PROFILE before relying on face unlock. Old captures remain on disk but cannot match with the new recognition model."
        )?;
    }
    if before.inference.execution_provider != after.inference.execution_provider
        || before.inference.device != after.inference.device
    {
        term.write_line(
            "After applying this acceleration change, gazed restarts by itself if the new provider needs a different runtime. Then run gaze doctor --benchmark to check the effective provider; CPU fallback may still be active."
        )?;
    }
    Ok(())
}

/// Rejects a value that names no camera source. Returns a warning for one that is saved but that
/// the daemon will refuse to capture from.
pub fn check_camera_setting(key: &str, config: &Config) -> anyhow::Result<Option<String>> {
    let sources: Vec<&str> = match key {
        "cameras.rgb" => config.cameras.rgb.iter().collect(),
        "cameras.ir" => Some(config.cameras.ir.trim())
            .filter(|source| !source.is_empty())
            .into_iter()
            .collect(),
        _ => return Ok(None),
    };
    for source in &sources {
        gaze_vision::camera::validate_source(source)
            .map_err(|e| anyhow::anyhow!("invalid value for `{key}`: {e}"))?;
    }
    Ok(sources
        .into_iter()
        .find(|source| !gaze_vision::camera::is_privileged_source(source))
        .map(|source| {
            format!(
                "Face authentication cannot capture from {source:?}. Use /dev/video<n>, usb:VVVV:PPPP, libcamera:<name>, or pipewiresrc target-object=<target>."
            )
        }))
}

fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty()
            && console::measure_text_width(&line) + 1 + console::measure_text_width(word) > width
        {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

fn write_wrapped(term: &Term, text: &str) -> std::io::Result<()> {
    let width = usize::from(term.size().1).clamp(20, 100);
    for line in wrap_words(text, width) {
        term.write_line(&line)?;
    }
    Ok(())
}

pub async fn run_config_wizard(
    term: &Term,
    proxy: &GazeProxy<'_>,
    mut config: Config,
    keyring_supported: gaze_core::dbus::KeyringSupport,
) -> anyhow::Result<()> {
    let theme = ColorfulTheme::default();
    let original = config.clone();
    write_wrapped(
        term,
        "Gaze settings — choose a section. Changes stay in this draft until you save. Esc returns to the menu; Ctrl+C discards the draft.",
    )?;
    loop {
        let choice = Select::with_theme(&theme)
            .with_prompt("Settings")
            .report(false)
            .items([
                "Cameras",
                "Security",
                "Lock screen and password prompts",
                "Advanced settings",
                "Review and save",
                "Discard and exit",
            ])
            .default(0)
            .interact_opt()?;
        let mut draft = config.clone();
        let result = match choice {
            Some(0) => match edit_cameras(term, &theme, &mut draft) {
                Ok(()) => {
                    if Confirm::with_theme(&theme)
                        .with_prompt("Check these cameras now")
                        .default(true)
                        .interact()?
                        && let Err(error) = crate::setup::check_cameras(&draft).await
                    {
                        term.write_line(&format!("Camera check: {error}. Choose Cameras to try another source; nothing has been saved."))?;
                    }
                    Ok(())
                }
                Err(error) if error.is::<BackToMenu>() => Err(error),
                Err(error) => {
                    term.write_line(&format!(
                        "{error}. Draft retained; choose a section to continue."
                    ))?;
                    continue;
                }
            },
            Some(1) => edit_security(&theme, &mut draft),
            Some(2) => edit_authentication(term, &theme, &mut draft),
            Some(3) => {
                match Select::with_theme(&theme)
                    .with_prompt("Advanced settings")
                    .report(false)
                    .items([
                        "Hardware acceleration",
                        "Camera tuning",
                        "Enrollment tuning",
                        "Photo spoof protection",
                        "Encryption and keyrings",
                        "Authentication workarounds",
                        "Back",
                    ])
                    .interact_opt()?
                {
                    Some(0) => edit_acceleration(term, &theme, &mut draft),
                    Some(1) => edit_camera_tuning(&theme, &mut draft),
                    Some(2) => edit_enrollment(&theme, &mut draft),
                    Some(3) => edit_liveness(&theme, &mut draft),
                    Some(4) => edit_storage(term, &theme, &mut draft, keyring_supported),
                    Some(5) => edit_authentication_tuning(&theme, &mut draft),
                    _ => Ok(()),
                }
            }
            Some(4) => {
                let changes = change_summary(&original, &config)?;
                if changes.is_empty() {
                    term.write_line("No changes to save.")?;
                    return Ok(());
                }
                for change in changes {
                    term.write_line(&format!("  {change}"))?;
                }
                print_apply_notes(&original, &config)?;
                if !Confirm::with_theme(&theme)
                    .with_prompt("Apply these changes")
                    .default(false)
                    .interact()?
                {
                    continue;
                }
                let saved = crate::run_busy(
                    "Saving settings",
                    "Preparing models and applying changes. Downloads may take a few minutes…"
                        .into(),
                    crate::tui::Tone::Info,
                    false,
                    async {
                        if keyring_supported.gnome || keyring_supported.kwallet {
                            apply_config_with_keyring_to_daemon(proxy, &config).await
                        } else {
                            apply_config_to_daemon(proxy, &config).await
                        }
                    },
                )
                .await?;
                if let Err(error) = saved {
                    term.write_line(&format!(
                        "Could not save: {error}. Your draft is still here; edit it or retry."
                    ))?;
                    continue;
                }
                term.write_line("✓ Settings saved.")?;
                for (enabled, backend) in [
                    (
                        config.storage.unlock_gnome_keyring,
                        gaze_security::keyring::Backend::Gnome,
                    ),
                    (
                        config.storage.unlock_kwallet,
                        gaze_security::keyring::Backend::KWallet,
                    ),
                ] {
                    if enabled
                        && Confirm::with_theme(&theme)
                            .with_prompt(format!("Set up {} password unlock now", backend.name()))
                            .default(true)
                            .interact()?
                    {
                        enroll_keyring(&config, backend)?;
                    }
                }
                return Ok(());
            }
            _ => {
                let pending = change_summary(&original, &config)?.len();
                if pending > 0
                    && !Confirm::with_theme(&theme)
                        .with_prompt(format!(
                            "Discard {pending} unsaved change{}",
                            if pending == 1 { "" } else { "s" }
                        ))
                        .default(false)
                        .interact_opt()?
                        .unwrap_or(false)
                {
                    continue;
                }
                term.write_line("Draft discarded. Settings unchanged.")?;
                return Ok(());
            }
        };
        match result {
            Ok(()) => config = draft,
            Err(error) if error.is::<BackToMenu>() => {
                term.write_line("Back to the menu; that section was left as it was.")?;
            }
            Err(error) => {
                term.write_line(&format!("{error}. Your draft has not been saved."))?;
            }
        }
    }
}

#[derive(Debug)]
struct BackToMenu;

impl std::fmt::Display for BackToMenu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("back to the settings menu")
    }
}

impl std::error::Error for BackToMenu {}

trait PickOrBack {
    type Answer;
    fn pick(self) -> anyhow::Result<Self::Answer>;
}

impl PickOrBack for Select<'_> {
    type Answer = usize;
    fn pick(self) -> anyhow::Result<usize> {
        self.interact_opt()?.ok_or_else(|| BackToMenu.into())
    }
}

impl PickOrBack for Confirm<'_> {
    type Answer = bool;
    fn pick(self) -> anyhow::Result<bool> {
        self.interact_opt()?.ok_or_else(|| BackToMenu.into())
    }
}

fn edit_cameras(term: &Term, theme: &ColorfulTheme, config: &mut Config) -> anyhow::Result<()> {
    let mut cameras = gaze_vision::camera::rgb_choices()
        .map_err(|e| anyhow::anyhow!("Could not list cameras: {e}"))?;
    ensure_configured_source_listed(&mut cameras, config.cameras.rgb.first());
    let mut default_cam_idx =
        gaze_vision::camera::source_index(&cameras, config.cameras.rgb.first());
    let keep_fallback_idx = if matches!(config.cameras.rgb, CameraSources::Ordered(_)) {
        default_cam_idx = cameras.len();
        cameras.push(CameraChoice::new(
            format!("Keep ordered fallback: {}", config.cameras.rgb),
            "",
        ));
        Some(default_cam_idx)
    } else {
        None
    };
    let cam_names: Vec<String> = cameras.iter().map(|choice| choice.label.clone()).collect();

    let selected_cam_idx = Select::with_theme(theme)
        .with_prompt("Color camera")
        .items(&cam_names)
        .default(default_cam_idx)
        .pick()?;

    if Some(selected_cam_idx) != keep_fallback_idx {
        config.cameras.rgb = cameras[selected_cam_idx].target.clone().into();
    }

    let mut ir_options = gaze_vision::camera::ir_choices();
    ensure_configured_source_listed(&mut ir_options, &config.cameras.ir);

    let ir_names: Vec<String> = ir_options
        .iter()
        .map(|choice| choice.label.clone())
        .collect();
    let default_ir_idx = gaze_vision::camera::source_index(&ir_options, &config.cameras.ir);

    let selected_ir_idx = Select::with_theme(theme)
        .with_prompt("Infrared camera (leave None unless you use one)")
        .items(&ir_names)
        .default(default_ir_idx)
        .pick()?;

    config.cameras.ir = ir_options[selected_ir_idx].target.clone();

    if config.cameras.rgb.is_empty() && config.cameras.ir.is_empty() {
        term.write_line(&format!(
            "{} No IR camera selected, so keeping the primary RGB camera",
            style("!").yellow().bold()
        ))?;
        config.cameras.rgb = gaze_core::config::DEFAULT_RGB_CAMERA.into();
    }

    Ok(())
}

fn edit_security(theme: &ColorfulTheme, config: &mut Config) -> anyhow::Result<()> {
    let selected = Select::with_theme(theme)
        .with_prompt("Security level")
        .items([
            "Low — faster, easier to match",
            "Medium — recommended",
            "High — stricter; re-enrollment may be needed",
            "Maximum — strictest; re-enrollment may be needed",
            "Custom — advanced tuning",
        ])
        .default(config.security.level_index() as usize)
        .pick()?;

    if let Some(level) = SecurityLevel::preset_from_index(selected) {
        config.security = level;
    } else {
        let seed = config.security.custom_form();

        let selected_det_idx = Select::with_theme(theme)
            .with_prompt("Custom detector level")
            .items(MODEL_QUALITY_OPTIONS)
            .default(SecurityLevel::model_quality_index(&seed.detector) as usize)
            .pick()?;
        let detector = SecurityLevel::model_quality_from_index(selected_det_idx).to_string();

        let selected_rec_idx = Select::with_theme(theme)
            .with_prompt("Custom recognizer level")
            .items(MODEL_QUALITY_OPTIONS)
            .default(SecurityLevel::model_quality_index(&seed.recognizer) as usize)
            .pick()?;
        let recognizer = SecurityLevel::model_quality_from_index(selected_rec_idx).to_string();

        let rgb_threshold = prompt_security_threshold(theme, "RGB", seed.rgb_threshold)?;
        let ir_threshold = prompt_security_threshold(theme, "IR", seed.ir_threshold)?;

        let selected_hybrid_idx = Select::with_theme(theme)
            .with_prompt("Custom hybrid combining policy")
            .items(HYBRID_POLICY_OPTIONS)
            .default(SecurityLevel::hybrid_policy_index_for_value(&seed.hybrid_policy) as usize)
            .pick()?;
        let hybrid_policy = SecurityLevel::hybrid_policy_from_index(selected_hybrid_idx);

        config.security = SecurityLevel::custom_with_thresholds(
            detector,
            recognizer,
            rgb_threshold,
            ir_threshold,
            hybrid_policy,
        );
    };

    Ok(())
}

fn edit_acceleration(
    term: &Term,
    theme: &ColorfulTheme,
    config: &mut Config,
) -> anyhow::Result<()> {
    if config.inference.is_representable() {
        let selected_execution_provider = Select::with_theme(theme)
            .with_prompt("Hardware acceleration (vendor runtime required; CPU is recommended)")
            .items(gaze_core::config::INFERENCE_EXECUTION_PROVIDER_LABELS)
            .default(config.inference.execution_provider_index() as usize)
            .pick()?;
        config.inference.execution_provider =
            gaze_core::config::InferenceConfig::execution_provider_from_index(
                selected_execution_provider,
            )
            .to_string();

        if config.inference.execution_provider == "openvino" {
            let selected_device = Select::with_theme(theme)
                .with_prompt("OpenVINO inference device")
                .items(INFERENCE_DEVICE_OPTIONS)
                .default(config.inference.device_index() as usize)
                .pick()?;
            config.inference.device =
                gaze_core::config::InferenceConfig::device_from_index(selected_device).to_string();
        } else {
            config.inference.device = if matches!(
                config.inference.execution_provider.as_str(),
                "auto" | "vitis"
            ) {
                "npu"
            } else {
                "cpu"
            }
            .to_string();
        }
    } else {
        term.write_line(&format!(
            "{} Keeping inference {}/{}: this build cannot change it",
            style("!").yellow().bold(),
            config.inference.execution_provider,
            config.inference.device
        ))?;
    }

    Ok(())
}

fn edit_authentication(
    term: &Term,
    theme: &ColorfulTheme,
    config: &mut Config,
) -> anyhow::Result<()> {
    term.write_line("On KDE lock/login screens, requiring confirmation uses your password instead of face unlock.")?;
    config.auth.require_confirmation_lock_screen = Confirm::with_theme(theme)
        .with_prompt(
            "Require confirmation (press Enter/Authenticate/OK) on the lock screen after face matches",
        )
        .default(config.auth.require_confirmation_lock_screen)
        .pick()?;

    config.auth.require_confirmation_elevation = Confirm::with_theme(theme)
        .with_prompt(
            "Require confirmation (press Enter/Authenticate/OK) for elevated auth (sudo, polkit, etc.) after face matches",
        )
        .default(config.auth.require_confirmation_elevation)
        .pick()?;

    config.auth.start_delay_ms = Input::with_theme(theme)
        .with_prompt(format!(
            "Start delay in milliseconds (0 disables, at most {MAX_AUTH_DELAY_MS})"
        ))
        .default(config.auth.start_delay_ms.min(MAX_AUTH_DELAY_MS))
        .validate_with(|value: &u64| {
            if *value <= MAX_AUTH_DELAY_MS {
                Ok(())
            } else {
                Err(format!("Use at most {MAX_AUTH_DELAY_MS} ms"))
            }
        })
        .interact_text()?;

    if config.auth.start_delay_ms > 0 {
        let scope_index = Select::with_theme(theme)
            .with_prompt("Apply the start delay to")
            .items(START_DELAY_SCOPE_LABELS)
            .default(
                AuthConfig::start_delay_scope_index_for_value(config.auth.start_delay_scope())
                    as usize,
            )
            .pick()?;
        config.auth.start_delay_scope = AuthConfig::start_delay_scope_from_index(scope_index);
    }

    Ok(())
}

fn edit_authentication_tuning(theme: &ColorfulTheme, config: &mut Config) -> anyhow::Result<()> {
    config.auth.abort_if_ssh = Confirm::with_theme(theme)
        .with_prompt("Abort face authentication for SSH sessions")
        .default(config.auth.abort_if_ssh)
        .pick()?;

    config.auth.abort_if_lid_closed = Confirm::with_theme(theme)
        .with_prompt("Abort face authentication when laptop lid is closed")
        .default(config.auth.abort_if_lid_closed)
        .pick()?;

    config.auth.abort_before_first_resume = Confirm::with_theme(theme)
        .with_prompt("Abort face authentication until the system has suspended and resumed once")
        .default(config.auth.abort_before_first_resume)
        .pick()?;

    config.auth.resume_grace_ms = Input::with_theme(theme)
        .with_prompt(format!("Resume grace period in milliseconds (delay auth after suspend, at most {MAX_AUTH_DELAY_MS})"))
        .default(config.auth.resume_grace_ms.min(MAX_AUTH_DELAY_MS))
        .validate_with(|value: &u64| {
            if *value <= MAX_AUTH_DELAY_MS {
                Ok(())
            } else {
                Err(format!("Use at most {MAX_AUTH_DELAY_MS} ms"))
            }
        })
        .interact_text()?;

    Ok(())
}

fn edit_enrollment(theme: &ColorfulTheme, config: &mut Config) -> anyhow::Result<()> {
    config.enrollment.max_templates = Input::with_theme(theme)
        .with_prompt("Max templates (sets of captures, 0 for no limit)")
        .default(config.enrollment.max_templates)
        .interact_text()?;

    let min_face_size_ratio: f64 = Input::with_theme(theme)
        .with_prompt(format!(
            "Minimum enrollment face size ratio ({MIN_ENROLLMENT_FACE_SIZE_RATIO:.2} - {MAX_ENROLLMENT_FACE_SIZE_RATIO:.2}; lower allows more distance)"
        ))
        .default(config.enrollment.min_face_size_ratio)
        .validate_with(|value: &f64| {
            if (MIN_ENROLLMENT_FACE_SIZE_RATIO..=MAX_ENROLLMENT_FACE_SIZE_RATIO).contains(value) {
                Ok(())
            } else {
                Err(format!(
                    "must be between {MIN_ENROLLMENT_FACE_SIZE_RATIO} and {MAX_ENROLLMENT_FACE_SIZE_RATIO}"
                ))
            }
        })
        .interact_text()?;
    config.enrollment.min_face_size_ratio = min_face_size_ratio;

    Ok(())
}

fn edit_liveness(theme: &ColorfulTheme, config: &mut Config) -> anyhow::Result<()> {
    config.liveness.enabled = Confirm::with_theme(theme)
        .with_prompt("Enable liveness anti-spoofing")
        .default(config.liveness.enabled)
        .pick()?;
    if config.liveness.enabled {
        config.liveness.threshold = Input::<String>::with_theme(theme)
            .with_prompt(format!(
                "Liveness threshold ({} - {})",
                MIN_LIVENESS_THRESHOLD, MAX_LIVENESS_THRESHOLD
            ))
            .default(config.liveness.threshold.to_string())
            .validate_with(|input: &String| match input.trim().parse::<f64>() {
                Ok(value)
                    if value.is_finite()
                        && (MIN_LIVENESS_THRESHOLD..=MAX_LIVENESS_THRESHOLD).contains(&value) =>
                {
                    Ok(())
                }
                Ok(_) => Err(format!(
                    "must be between {MIN_LIVENESS_THRESHOLD} and {MAX_LIVENESS_THRESHOLD}"
                )),
                Err(_) => Err("must be a number".to_string()),
            })
            .interact_text()?
            .trim()
            .parse::<f64>()
            .unwrap_or(0.8);
        config.liveness.max_seconds = Input::with_theme(theme)
            .with_prompt(format!(
                "Liveness max seconds ({MIN_LIVENESS_MAX_SECONDS} - {MAX_LIVENESS_MAX_SECONDS})"
            ))
            .default(config.liveness.max_seconds)
            .validate_with(|value: &f64| {
                if *value >= MIN_LIVENESS_MAX_SECONDS && *value <= MAX_LIVENESS_MAX_SECONDS {
                    Ok(())
                } else {
                    Err(format!(
                        "must be between {MIN_LIVENESS_MAX_SECONDS} and {MAX_LIVENESS_MAX_SECONDS}"
                    ))
                }
            })
            .interact_text()?;
    }

    Ok(())
}

fn edit_storage(
    term: &Term,
    theme: &ColorfulTheme,
    config: &mut Config,
    keyring_supported: gaze_core::dbus::KeyringSupport,
) -> anyhow::Result<()> {
    config.storage.encrypt_templates = Confirm::with_theme(theme)
        .with_prompt("Encrypt face templates at rest using TPM 2.0")
        .default(config.storage.encrypt_templates)
        .pick()?;

    let keyring_prerequisites = config.storage.encrypt_templates && config.liveness.enabled;
    for (was_on, name) in [
        (config.storage.unlock_gnome_keyring, "GNOME Keyring"),
        (config.storage.unlock_kwallet, "KWallet"),
    ] {
        if was_on && !keyring_prerequisites {
            term.write_line(&format!(
                "{} Turning off {name} unlock: it needs both template encryption and liveness",
                style("!").yellow().bold()
            ))?;
        }
    }

    config.storage.unlock_gnome_keyring = if keyring_supported.gnome && keyring_prerequisites {
        Confirm::with_theme(theme)
            .with_prompt("Enable TPM-backed GNOME Keyring unlock for GDM or greetd face logins")
            .default(config.storage.unlock_gnome_keyring)
            .pick()?
    } else {
        false
    };

    config.storage.unlock_kwallet = if keyring_supported.kwallet && keyring_prerequisites {
        Confirm::with_theme(theme)
            .with_prompt("Enable TPM-backed KWallet unlock for KDE face logins")
            .default(config.storage.unlock_kwallet)
            .pick()?
    } else {
        false
    };

    Ok(())
}

fn edit_camera_tuning(theme: &ColorfulTheme, config: &mut Config) -> anyhow::Result<()> {
    config.cameras.dark_luma_threshold = Input::<u8>::with_theme(theme)
        .with_prompt("Darkness cutoff: reject frames below this mean brightness (0-255)")
        .default(config.cameras.dark_luma_threshold)
        .interact_text()?;

    edit_ir_tuning(theme, config)
}

fn edit_ir_tuning(theme: &ColorfulTheme, config: &mut Config) -> anyhow::Result<()> {
    if config.cameras.ir.is_empty() {
        config.cameras.emitter_enabled = false;
        return Ok(());
    }

    config.cameras.emitter_enabled = Confirm::with_theme(theme)
        .with_prompt("Force IR emitter override (only use if emitter stays off automatically)")
        .default(config.cameras.emitter_enabled)
        .pick()?;

    if !config.cameras.rgb.is_empty() {
        let capture_idx = Select::with_theme(theme)
            .with_prompt("Capture RGB and IR at the same time (faster, but some webcams cannot)")
            .items(gaze_core::config::PARALLEL_CAPTURE_LABELS.as_slice())
            .default(config.cameras.parallel_capture_index() as usize)
            .pick()?;
        config.cameras.parallel_capture =
            gaze_core::config::CameraConfig::parallel_capture_from_index(capture_idx);
    }

    Ok(())
}

// The wizard runs unprivileged, but storing a credential needs root, which `gaze keyring` obtains.
fn enroll_keyring(config: &Config, backend: gaze_security::keyring::Backend) -> anyhow::Result<()> {
    if crate::is_root() {
        return keyring::enroll(&get_current_user(), config, backend);
    }
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command.arg("keyring");
    if backend == gaze_security::keyring::Backend::KWallet {
        command.arg("--kwallet");
    }
    let status = command.status()?;
    anyhow::ensure!(
        status.success(),
        "{} password enrollment did not complete",
        backend.name()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuning_without_an_ir_camera_keeps_the_parallel_capture_mode() {
        for mode in gaze_core::config::PARALLEL_CAPTURE_OPTIONS {
            let mut config = Config::default();
            config.cameras.parallel_capture = mode.to_string();
            config.cameras.emitter_enabled = true;
            edit_ir_tuning(&ColorfulTheme::default(), &mut config).unwrap();
            assert_eq!(config.cameras.parallel_capture, mode);
            assert!(!config.cameras.emitter_enabled);
        }
    }

    #[test]
    fn camera_settings_must_name_a_camera_source() {
        let check = |key: &str, value: &str| {
            check_camera_setting(key, &Config::default().with_key(key, value).unwrap())
        };
        for key in ["cameras.rgb", "cameras.ir"] {
            for value in [
                "",
                "primary",
                "/dev/video93",
                "usb:046d:085e",
                "libcamera:\\_SB_.PC00.LNK1",
                "pipewiresrc target-object=v4l2_input.pci-0000_00_14.0",
            ] {
                assert_eq!(check(key, value).unwrap(), None, "{key} {value:?}");
            }
            for value in [
                "banana",
                "/dev/videoX",
                "usb:banana",
                "libcamera:",
                "/dev/null",
            ] {
                let error = check(key, value).unwrap_err().to_string();
                assert!(error.contains(key), "{error}");
            }
            assert!(
                check(key, "/dev/v4l/by-id/usb-cam-index0")
                    .unwrap()
                    .is_some()
            );
        }
        assert_eq!(
            check("cameras.rgb", r#"["usb:046d:081b", "primary"]"#).unwrap(),
            None
        );
        assert_eq!(check("cameras.rgb", "[]").unwrap(), None);
        assert!(check("cameras.rgb", r#"["primary", "banana"]"#).is_err());
        assert!(check("cameras.ir", r#"["/dev/video2"]"#).is_err());
    }

    #[test]
    fn an_unusable_camera_already_saved_does_not_block_other_settings() {
        let mut config = Config::default();
        config.cameras.rgb = "banana".into();
        assert_eq!(
            check_camera_setting("liveness.enabled", &config).unwrap(),
            None
        );
    }

    #[test]
    fn wrap_words_breaks_only_between_words() {
        let lines = wrap_words("Changes stay in this draft until you save.", 12);
        assert_eq!(
            lines,
            ["Changes stay", "in this", "draft until", "you save."]
        );
        assert!(lines.iter().all(|line| line.chars().count() <= 12));
        assert_eq!(
            wrap_words("unbreakable-long-word here", 5),
            ["unbreakable-long-word", "here"]
        );
        assert!(wrap_words("   ", 10).is_empty());
    }

    #[test]
    fn review_only_lists_changed_fields_and_keeps_sections() {
        let before = Config::default();
        let mut after = before.clone();
        after.auth.start_delay_ms = 3000;
        after.cameras.dark_luma_threshold = 30;
        let changes = change_summary(&before, &after).unwrap();
        assert_eq!(changes.len(), 2);
        assert!(
            changes
                .iter()
                .any(|line| line == "auth.start_delay_ms: 0 → 3000")
        );
        assert!(
            changes
                .iter()
                .any(|line| line == "cameras.dark_luma_threshold: 20 → 30")
        );
        assert!(change_summary(&before, &before).unwrap().is_empty());
    }

    #[test]
    fn review_lists_changes_inside_camera_lists() {
        let mut before = Config::default();
        before.cameras.rgb = CameraSources::Ordered(vec!["primary".into()]);
        let mut after = before.clone();
        after.cameras.rgb = CameraSources::Ordered(vec!["usb:046d:081b".into(), "primary".into()]);
        let changes = change_summary(&before, &after).unwrap();
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert!(changes[0].starts_with("cameras.rgb: "), "{changes:?}");
        assert!(changes[0].contains("usb:046d:081b"), "{changes:?}");
    }

    #[test]
    fn a_configured_camera_that_is_not_enumerated_is_still_offered() {
        let mut options = vec![CameraChoice::new("Built-in", "/dev/video0")];

        ensure_configured_source_listed(&mut options, "/dev/video9");

        assert_eq!(options.len(), 2);
        assert_eq!(
            options[1],
            CameraChoice::new("/dev/video9 (configured)", "/dev/video9"),
            "a camera that is unplugged right now must not silently change"
        );
    }

    #[test]
    fn an_enumerated_camera_is_not_listed_twice() {
        let mut options = vec![CameraChoice::new("Built-in", "/dev/video0")];

        ensure_configured_source_listed(&mut options, "/dev/video0");
        ensure_configured_source_listed(&mut options, "  /dev/video0  ");

        assert_eq!(options.len(), 1);
    }

    #[test]
    fn a_configured_node_keeps_its_value_on_the_pipewire_entry_behind_it() {
        let mut options = vec![
            CameraChoice::new("Built-in", "/dev/video0"),
            CameraChoice {
                label: "IR Camera".to_string(),
                target: "pipewiresrc target-object=v4l2_input.ir".to_string(),
                node: Some("/dev/video93".to_string()),
            },
        ];

        ensure_configured_source_listed(&mut options, "/dev/video93");

        assert_eq!(options.len(), 2);
        assert_eq!(options[1].label, "IR Camera");
        assert_eq!(options[1].target, "/dev/video93");
    }

    #[test]
    fn an_unset_camera_adds_no_option() {
        let mut options = vec![CameraChoice::new("Built-in", "/dev/video0")];

        ensure_configured_source_listed(&mut options, "");
        ensure_configured_source_listed(&mut options, "   ");

        assert_eq!(options.len(), 1);
    }
}
