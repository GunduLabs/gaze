// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use tracing::{info, warn};

mod security;

pub use security::{CustomSecurityForm, SecurityField, SecurityLevel, SecurityValidationError};

pub const CONFIG_PATH: &str = "/etc/gaze/config.toml";
pub const CONFIG_VERSION: u32 = 1;
pub const USERS_DIR: &str = "/var/lib/gaze/users";
pub const MODELS_DIR: &str = "/var/cache/gaze";
pub const DEFAULT_RGB_CAMERA: &str = "primary";
pub const SECURITY_LEVEL_OPTIONS: [&str; 5] = ["low", "medium", "high", "maximum", "custom"];
pub const SECURITY_LEVEL_LABELS: [&str; 5] = ["Low", "Medium", "High", "Maximum", "Custom"];
pub const MODEL_QUALITY_OPTIONS: [&str; 2] = ["standard", "accurate"];
pub const MODEL_QUALITY_LABELS: [&str; 2] = ["Standard", "Accurate"];
pub const HYBRID_POLICY_OPTIONS: [&str; 4] = ["default", "or", "fallback_on_dark", "and"];
pub const HYBRID_POLICY_LABELS: [&str; 4] = ["Default", "Or", "Fallback on dark", "And"];
pub const PARALLEL_CAPTURE_OPTIONS: [&str; 3] = ["never", "auto", "always"];
pub const PARALLEL_CAPTURE_LABELS: [&str; 3] = [
    "Never (capture RGB, then IR)",
    "Auto (parallel when the camera allows it)",
    "Always (capture RGB and IR at once)",
];
pub const START_DELAY_SCOPE_OPTIONS: [&str; 2] = ["all", "screen_lock"];
pub const START_DELAY_SCOPE_LABELS: [&str; 2] = [
    "All face authentication (including sudo)",
    "Screen lockers only",
];
// Clients validate syntax independently of the daemon's installed vendor runtime.
pub const INFERENCE_EXECUTION_PROVIDER_OPTIONS: [&str; 4] = ["cpu", "auto", "openvino", "vitis"];
pub const INFERENCE_EXECUTION_PROVIDER_LABELS: [&str; 4] =
    ["CPU", "Automatic (NPU)", "Intel OpenVINO", "AMD Ryzen AI"];
pub const INFERENCE_DEVICE_OPTIONS: [&str; 3] = ["cpu", "gpu", "npu"];
pub const INFERENCE_DEVICE_LABELS: [&str; 3] = ["CPU", "GPU", "NPU"];
pub const DEFAULT_ENROLLMENT_MIN_FACE_SIZE_RATIO: f64 = 0.25;
pub const MIN_ENROLLMENT_FACE_SIZE_RATIO: f64 = 0.10;
pub const MAX_ENROLLMENT_FACE_SIZE_RATIO: f64 = 0.75;
pub const DEFAULT_SECURITY_THRESHOLD: f64 = 0.4;
pub const MIN_SECURITY_THRESHOLD: f64 = 0.10;
pub const MAX_SECURITY_THRESHOLD: f64 = 0.99;
pub const MIN_LIVENESS_THRESHOLD: f64 = 0.10;
pub const MAX_LIVENESS_THRESHOLD: f64 = 1.0;
pub const MIN_LIVENESS_MAX_SECONDS: f64 = 0.2;
pub const MAX_LIVENESS_MAX_SECONDS: f64 = 30.0;
pub const DEFAULT_LIVENESS_MAX_SECONDS: f64 = 2.0;
pub const MIN_LIVENESS_FRAMES: u32 = 6;
pub const DEFAULT_IR_LIVENESS_THRESHOLD: f64 = 0.5;
pub const DEFAULT_CAMERA_FPS: f64 = 30.0;
pub const DEFAULT_DURESS_CLOSED_THRESHOLD: f64 = 0.9;
pub const MIN_DURESS_CLOSED_THRESHOLD: f64 = 0.5;
pub const MAX_DURESS_CLOSED_THRESHOLD: f64 = 0.99;
pub const DEFAULT_DURESS_HOLD_MS: u64 = 600;
pub const MAX_DURESS_HOLD_MS: u64 = 5000;
pub const MAX_AUTH_DELAY_MS: u64 = 10_000;
pub const MAX_IR_FRAME_DIMENSION: u32 = 4096;
pub const MAX_CAMERA_FALLBACKS: usize = 3;
pub const CAMERA_FALLBACK_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);
const DEFAULT_CONFIG_MODE: u32 = 0o644;

pub fn index_of(options: &[&str], value: &str, fallback: u32) -> u32 {
    options
        .iter()
        .position(|option| *option == value)
        .map(|index| index as u32)
        .unwrap_or(fallback)
}

pub fn value_at(options: &[&'static str], index: usize, fallback: &'static str) -> &'static str {
    options.get(index).copied().unwrap_or(fallback)
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Config {
    #[serde(default = "current_config_version")]
    pub version: u32,
    #[serde(default)]
    pub inference: InferenceConfig,
    #[serde(default)]
    pub security: SecurityLevel,
    #[serde(default)]
    pub cameras: CameraConfig,
    #[serde(default)]
    pub auth: AuthConfig,
    #[serde(default)]
    pub enrollment: EnrollmentConfig,
    #[serde(default)]
    pub liveness: LivenessConfig,
    #[serde(default)]
    pub storage: StorageConfig,
    #[serde(default)]
    pub duress: DuressConfig,
}

fn current_config_version() -> u32 {
    CONFIG_VERSION
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            inference: InferenceConfig::default(),
            security: SecurityLevel::default(),
            cameras: CameraConfig::default(),
            auth: AuthConfig::default(),
            enrollment: EnrollmentConfig::default(),
            liveness: LivenessConfig::default(),
            storage: StorageConfig::default(),
            duress: DuressConfig::default(),
        }
    }
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct InferenceConfig {
    #[serde(default = "default_execution_provider")]
    pub execution_provider: String,
    #[serde(default = "default_inference_device")]
    pub device: String,
}

fn default_execution_provider() -> String {
    "cpu".to_string()
}

fn default_inference_device() -> String {
    "cpu".to_string()
}

impl Default for InferenceConfig {
    fn default() -> Self {
        Self {
            execution_provider: default_execution_provider(),
            device: default_inference_device(),
        }
    }
}

impl InferenceConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if !INFERENCE_EXECUTION_PROVIDER_OPTIONS.contains(&self.execution_provider.as_str()) {
            anyhow::bail!(
                "invalid inference.execution_provider {:?}: expected one of {:?}",
                self.execution_provider,
                INFERENCE_EXECUTION_PROVIDER_OPTIONS
            );
        }
        if !INFERENCE_DEVICE_OPTIONS.contains(&self.device.as_str()) {
            anyhow::bail!(
                "invalid inference.device {:?}: expected one of {:?}",
                self.device,
                INFERENCE_DEVICE_OPTIONS
            );
        }
        if self.execution_provider == "cpu" && self.device != "cpu" {
            anyhow::bail!(
                "inference.device must be \"cpu\" when inference.execution_provider is \"cpu\""
            );
        }
        if matches!(self.execution_provider.as_str(), "auto" | "vitis") && self.device != "npu" {
            anyhow::bail!(
                "inference.device must be \"npu\" when inference.execution_provider is {:?}",
                self.execution_provider
            );
        }
        Ok(())
    }

    pub fn is_representable(&self) -> bool {
        INFERENCE_EXECUTION_PROVIDER_OPTIONS.contains(&self.execution_provider.as_str())
            && INFERENCE_DEVICE_OPTIONS.contains(&self.device.as_str())
    }

    pub fn execution_provider_index(&self) -> u32 {
        index_of(
            &INFERENCE_EXECUTION_PROVIDER_OPTIONS,
            &self.execution_provider,
            0,
        )
    }

    pub fn device_index(&self) -> u32 {
        index_of(&INFERENCE_DEVICE_OPTIONS, &self.device, 0)
    }

    pub fn execution_provider_from_index(index: usize) -> &'static str {
        value_at(&INFERENCE_EXECUTION_PROVIDER_OPTIONS, index, "cpu")
    }

    pub fn device_from_index(index: usize) -> &'static str {
        value_at(&INFERENCE_DEVICE_OPTIONS, index, "cpu")
    }
}

// Its own table: a security preset replaces `[security]` wholesale, resetting it.
#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct StorageConfig {
    #[serde(default = "default_true")]
    pub encrypt_templates: bool,
    #[serde(default = "default_false")]
    pub unlock_gnome_keyring: bool,
    #[serde(default = "default_false")]
    pub unlock_kwallet: bool,
}

impl Config {
    /// Disable keyring unlock when prerequisites are missing. Returns whether it was cleared.
    pub fn clamp_keyring(&mut self) -> bool {
        if self.storage.validate_keyring(&self.liveness).is_err() {
            self.storage.unlock_gnome_keyring = false;
            self.storage.unlock_kwallet = false;
            return true;
        }
        false
    }
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            encrypt_templates: true,
            unlock_gnome_keyring: false,
            unlock_kwallet: false,
        }
    }
}

impl StorageConfig {
    pub fn validate_keyring(&self, liveness: &LivenessConfig) -> anyhow::Result<()> {
        if (self.unlock_gnome_keyring || self.unlock_kwallet)
            && (!self.encrypt_templates || !liveness.enabled)
        {
            anyhow::bail!("keyring unlock requires storage.encrypt_templates and liveness.enabled");
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct DuressConfig {
    #[serde(default = "default_false")]
    pub enabled: bool,
    #[serde(default = "default_duress_closed_threshold")]
    pub closed_threshold: f64,
    #[serde(default = "default_duress_hold_ms")]
    pub hold_ms: u64,
}

fn default_duress_closed_threshold() -> f64 {
    DEFAULT_DURESS_CLOSED_THRESHOLD
}

fn default_duress_hold_ms() -> u64 {
    DEFAULT_DURESS_HOLD_MS
}

impl Default for DuressConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            closed_threshold: default_duress_closed_threshold(),
            hold_ms: default_duress_hold_ms(),
        }
    }
}

impl DuressConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if !Self::closed_threshold_in_range(self.closed_threshold) {
            anyhow::bail!(
                "duress.closed_threshold must be between {} and {}, got {}",
                MIN_DURESS_CLOSED_THRESHOLD,
                MAX_DURESS_CLOSED_THRESHOLD,
                self.closed_threshold
            );
        }
        if self.hold_ms > MAX_DURESS_HOLD_MS {
            anyhow::bail!(
                "duress.hold_ms must be at most {}, got {}",
                MAX_DURESS_HOLD_MS,
                self.hold_ms
            );
        }
        Ok(())
    }

    fn closed_threshold_in_range(threshold: f64) -> bool {
        threshold.is_finite()
            && (MIN_DURESS_CLOSED_THRESHOLD..=MAX_DURESS_CLOSED_THRESHOLD).contains(&threshold)
    }

    pub fn effective_closed_threshold(&self) -> f32 {
        if Self::closed_threshold_in_range(self.closed_threshold) {
            self.closed_threshold as f32
        } else {
            DEFAULT_DURESS_CLOSED_THRESHOLD as f32
        }
    }

    pub fn effective_hold(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.hold_ms.min(MAX_DURESS_HOLD_MS))
    }

    pub fn effective_hold_frames(&self, fps: f64) -> u32 {
        (self.effective_hold().as_secs_f64() * sanitized_fps(fps)).ceil() as u32 + 1
    }
}

fn sanitized_fps(fps: f64) -> f64 {
    if fps > 0.0 && fps.is_finite() {
        fps
    } else {
        DEFAULT_CAMERA_FPS
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LivenessConfig {
    #[serde(default = "default_liveness_enabled")]
    pub enabled: bool,
    #[serde(default = "default_liveness_threshold")]
    pub threshold: f64,
    #[serde(default = "default_max_seconds")]
    pub max_seconds: f64,
    #[serde(default)]
    pub ir_model: bool,
    #[serde(default = "default_ir_liveness_threshold")]
    pub ir_threshold: f64,
}

fn default_liveness_enabled() -> bool {
    true
}
fn default_liveness_threshold() -> f64 {
    0.8
}
fn default_max_seconds() -> f64 {
    DEFAULT_LIVENESS_MAX_SECONDS
}
fn default_ir_liveness_threshold() -> f64 {
    DEFAULT_IR_LIVENESS_THRESHOLD
}

impl Default for LivenessConfig {
    fn default() -> Self {
        Self {
            enabled: default_liveness_enabled(),
            threshold: default_liveness_threshold(),
            max_seconds: default_max_seconds(),
            ir_model: false,
            ir_threshold: default_ir_liveness_threshold(),
        }
    }
}

impl LivenessConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if !Self::threshold_in_range(self.threshold) {
            anyhow::bail!(
                "liveness.threshold must be between {} and {}, got {}",
                MIN_LIVENESS_THRESHOLD,
                MAX_LIVENESS_THRESHOLD,
                self.threshold
            );
        }
        if !Self::max_seconds_in_range(self.max_seconds) {
            anyhow::bail!(
                "liveness.max_seconds must be between {} and {}, got {}",
                MIN_LIVENESS_MAX_SECONDS,
                MAX_LIVENESS_MAX_SECONDS,
                self.max_seconds
            );
        }
        if !Self::threshold_in_range(self.ir_threshold) {
            anyhow::bail!(
                "liveness.ir_threshold must be between {} and {}, got {}",
                MIN_LIVENESS_THRESHOLD,
                MAX_LIVENESS_THRESHOLD,
                self.ir_threshold
            );
        }
        Ok(())
    }

    fn threshold_in_range(threshold: f64) -> bool {
        threshold.is_finite()
            && (MIN_LIVENESS_THRESHOLD..=MAX_LIVENESS_THRESHOLD).contains(&threshold)
    }

    fn max_seconds_in_range(max_seconds: f64) -> bool {
        max_seconds.is_finite()
            && (MIN_LIVENESS_MAX_SECONDS..=MAX_LIVENESS_MAX_SECONDS).contains(&max_seconds)
    }

    pub fn effective_threshold(&self) -> f64 {
        if Self::threshold_in_range(self.threshold) {
            self.threshold
        } else {
            default_liveness_threshold()
        }
    }

    pub fn effective_ir_threshold(&self) -> f64 {
        if Self::threshold_in_range(self.ir_threshold) {
            self.ir_threshold
        } else {
            default_ir_liveness_threshold()
        }
    }

    pub fn ir_model_enabled(&self) -> bool {
        self.enabled && self.ir_model
    }

    pub fn effective_max_seconds(&self) -> f64 {
        if Self::max_seconds_in_range(self.max_seconds) {
            self.max_seconds
        } else {
            default_max_seconds()
        }
    }

    pub fn time_beyond_default(&self) -> std::time::Duration {
        std::time::Duration::from_secs_f64(
            (self.effective_max_seconds() - DEFAULT_LIVENESS_MAX_SECONDS).max(0.0),
        )
    }

    pub fn effective_max_frames(&self, fps: f64) -> u32 {
        let frames = (self.effective_max_seconds() * sanitized_fps(fps)).round() as u32;
        frames.max(MIN_LIVENESS_FRAMES)
    }
}

/// A single camera source, or an ordered list tried until one opens.
/// Keep the input shape when saving so existing string configurations stay unchanged.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(untagged)]
pub enum CameraSources {
    Single(String),
    Ordered(Vec<String>),
}

impl CameraSources {
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        let sources = match self {
            Self::Single(source) => std::slice::from_ref(source),
            Self::Ordered(sources) => sources.as_slice(),
        };
        sources
            .iter()
            .map(|source| source.trim())
            .filter(|source| !source.is_empty())
    }

    pub fn is_empty(&self) -> bool {
        self.iter().next().is_none()
    }

    pub fn first(&self) -> &str {
        self.iter().next().unwrap_or_default()
    }
}

impl From<String> for CameraSources {
    fn from(source: String) -> Self {
        Self::Single(source)
    }
}

impl From<&str> for CameraSources {
    fn from(source: &str) -> Self {
        Self::Single(source.to_string())
    }
}

impl std::fmt::Display for CameraSources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Single(source) => source.fmt(f),
            Self::Ordered(sources) => write!(f, "{sources:?}"),
        }
    }
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct CameraConfig {
    #[serde(default = "default_rgb_device")]
    pub rgb: CameraSources,
    #[serde(default)]
    pub allow_nonphysical_rgb: bool,
    #[serde(default)]
    pub allow_untrusted_rgb_writers: bool,
    #[serde(default)]
    pub ir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ir_frame_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ir_frame_height: Option<u32>,
    #[serde(default)]
    pub emitter_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ir_source_marker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ir_source_driver: Option<String>,
    #[serde(default = "default_dark_luma_threshold")]
    pub dark_luma_threshold: u8,
    #[serde(default = "default_parallel_capture")]
    pub parallel_capture: String,
    #[serde(default = "default_true")]
    pub auto_rotate: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback: Vec<CameraSystem>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct CameraSystem {
    #[serde(
        default = "no_camera_sources",
        skip_serializing_if = "CameraSources::is_empty"
    )]
    pub rgb: CameraSources,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ir_frame_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ir_frame_height: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub emitter_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ir_source_marker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ir_source_driver: Option<String>,
}

impl CameraSystem {
    pub fn is_empty(&self) -> bool {
        self.rgb.is_empty() && self.ir.trim().is_empty()
    }
}

fn no_camera_sources() -> CameraSources {
    CameraSources::Ordered(Vec::new())
}

/// Provenance an operator declares for a virtual IR capture node that a
/// privileged userspace bridge (for example a v4l2loopback relay for an IPU6
/// sensor) feeds. The marker is a root-owned file, writable only by root, that
/// names the physical `/dev/video*` node the bridge relays. See
/// `cameras.ir_source_marker` and `cameras.ir_source_driver`.
#[derive(Clone, Copy, Debug)]
pub struct BridgeSource<'a> {
    /// Root-owned marker file naming the physical source node.
    pub marker: &'a str,
    /// Driver the source node must be bound to, when pinned.
    pub source_driver: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NonphysicalRgbOptIn {
    pub enabled: bool,
    pub allow_untrusted_writers: bool,
}

fn default_rgb_device() -> CameraSources {
    DEFAULT_RGB_CAMERA.into()
}

fn ir_frame_dimension_valid(dimension: u32) -> bool {
    (1..=MAX_IR_FRAME_DIMENSION).contains(&dimension)
}

fn default_dark_luma_threshold() -> u8 {
    20
}

fn default_parallel_capture() -> String {
    "auto".to_string()
}

impl CameraConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if !PARALLEL_CAPTURE_OPTIONS.contains(&self.parallel_capture.as_str()) {
            anyhow::bail!(
                "invalid cameras.parallel_capture {:?}: expected one of {:?}",
                self.parallel_capture,
                PARALLEL_CAPTURE_OPTIONS
            );
        }
        self.validate_ir_bridge_source()?;
        if self.allow_untrusted_rgb_writers && !self.allow_nonphysical_rgb {
            anyhow::bail!(
                "cameras.allow_untrusted_rgb_writers requires cameras.allow_nonphysical_rgb"
            );
        }
        match (self.ir_frame_width, self.ir_frame_height) {
            (None, None) => {}
            (Some(_), None) | (None, Some(_)) => anyhow::bail!(
                "cameras.ir_frame_width and cameras.ir_frame_height must be set together"
            ),
            (Some(width), Some(height)) => {
                if !ir_frame_dimension_valid(width) || !ir_frame_dimension_valid(height) {
                    anyhow::bail!(
                        "cameras.ir_frame_width and cameras.ir_frame_height must be between 1 and \
                         {MAX_IR_FRAME_DIMENSION}, got {width}x{height}"
                    );
                }
            }
        }
        if self.fallback.len() > MAX_CAMERA_FALLBACKS {
            anyhow::bail!(
                "cameras.fallback lists {} camera systems; at most {MAX_CAMERA_FALLBACKS} are tried",
                self.fallback.len()
            );
        }
        for (index, system) in self.fallback.iter().enumerate() {
            if system.is_empty() {
                anyhow::bail!(
                    "cameras.fallback entry {} sets neither rgb nor ir",
                    index + 1
                );
            }
        }
        for (index, system) in self.systems().iter().enumerate().skip(1) {
            system
                .validate()
                .with_context(|| format!("in cameras.fallback entry {index}"))?;
        }
        Ok(())
    }

    pub fn systems(&self) -> Vec<CameraConfig> {
        let primary = CameraConfig {
            fallback: Vec::new(),
            ..self.clone()
        };
        let fallbacks = self
            .fallback
            .iter()
            .filter(|system| !system.is_empty())
            .take(MAX_CAMERA_FALLBACKS)
            .map(|system| CameraConfig {
                rgb: system.rgb.clone(),
                ir: system.ir.clone(),
                ir_frame_width: system.ir_frame_width,
                ir_frame_height: system.ir_frame_height,
                emitter_enabled: system.emitter_enabled,
                ir_source_marker: system.ir_source_marker.clone(),
                ir_source_driver: system.ir_source_driver.clone(),
                ..primary.clone()
            })
            .collect::<Vec<_>>();
        std::iter::once(primary).chain(fallbacks).collect()
    }

    pub fn has_ir(&self) -> bool {
        self.systems()
            .iter()
            .any(|system| !system.ir.trim().is_empty())
    }

    pub fn has_rgb(&self) -> bool {
        self.systems().iter().any(|system| !system.rgb.is_empty())
    }

    pub fn fallback_budget(&self) -> std::time::Duration {
        let fallbacks = self.systems().len().saturating_sub(1) as u32;
        CAMERA_FALLBACK_BUDGET * fallbacks
    }

    pub fn inherit_fallback(&mut self, current: &CameraConfig) {
        self.fallback = current.fallback.clone();
    }

    pub fn ir_frame_size(&self) -> Option<(u32, u32)> {
        let width = self.ir_frame_width?;
        let height = self.ir_frame_height?;
        (ir_frame_dimension_valid(width) && ir_frame_dimension_valid(height))
            .then_some((width, height))
    }

    pub fn validate_ir_bridge_source(&self) -> anyhow::Result<()> {
        match (&self.ir_source_marker, &self.ir_source_driver) {
            (None, Some(_)) => {
                anyhow::bail!("cameras.ir_source_driver requires cameras.ir_source_marker")
            }
            (Some(marker), _) if !Path::new(marker).is_absolute() => {
                anyhow::bail!("cameras.ir_source_marker must be an absolute path, got {marker:?}")
            }
            (_, Some(driver)) if driver.is_empty() || driver.trim() != driver => {
                anyhow::bail!(
                    "cameras.ir_source_driver must be a driver name without surrounding \
                     whitespace, got {driver:?}"
                )
            }
            _ => Ok(()),
        }
    }

    pub fn ir_bridge_source(&self) -> Option<BridgeSource<'_>> {
        self.validate_ir_bridge_source().ok()?;
        self.ir_source_marker.as_deref().map(|marker| BridgeSource {
            marker,
            source_driver: self.ir_source_driver.as_deref(),
        })
    }

    /// Loading only warns on an invalid pair, so the writer key is masked here.
    pub fn nonphysical_rgb_opt_in(&self) -> NonphysicalRgbOptIn {
        NonphysicalRgbOptIn {
            enabled: self.allow_nonphysical_rgb,
            allow_untrusted_writers: self.allow_untrusted_rgb_writers && self.allow_nonphysical_rgb,
        }
    }

    /// Copies the file-only bridge provenance keys from `current`. D-Bus config
    /// updates cannot carry them; without this a GUI save would clear them.
    pub fn inherit_ir_bridge_source(&mut self, current: &CameraConfig) {
        let valid = current.validate_ir_bridge_source().is_ok();
        self.ir_source_marker = current.ir_source_marker.clone().filter(|_| valid);
        self.ir_source_driver = current.ir_source_driver.clone().filter(|_| valid);
    }

    pub fn inherit_nonphysical_rgb(&mut self, current: &CameraConfig) {
        let opt_in = current.nonphysical_rgb_opt_in();
        self.allow_nonphysical_rgb = opt_in.enabled;
        self.allow_untrusted_rgb_writers = opt_in.allow_untrusted_writers;
    }

    pub fn set_ir_frame_size(&mut self, size: Option<(u32, u32)>) {
        self.ir_frame_width = size.map(|(width, _)| width);
        self.ir_frame_height = size.map(|(_, height)| height);
    }

    pub fn parallel_capture(&self) -> &str {
        if PARALLEL_CAPTURE_OPTIONS.contains(&self.parallel_capture.as_str()) {
            &self.parallel_capture
        } else {
            "never"
        }
    }

    pub fn parallel_capture_index(&self) -> u32 {
        index_of(&PARALLEL_CAPTURE_OPTIONS, self.parallel_capture(), 0)
    }

    pub fn parallel_capture_from_index(index: usize) -> String {
        value_at(&PARALLEL_CAPTURE_OPTIONS, index, "never").to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthSurface {
    ScreenLock,
    Elevation,
    Login,
    /// No PAM prompt is involved, as with `gaze test` or the GUI test button.
    /// These calls go straight to the daemon, so there is no locker to step away from.
    Direct,
}

const ELEVATION_SERVICES: [&str; 9] = [
    "sudo",
    "sudo-i",
    "su",
    "su-l",
    "doas",
    "run0",
    "systemd-run0",
    "polkit-1",
    "pkexec",
];

const LOGIN_SERVICES: [&str; 11] = [
    "login",
    "sddm",
    "lightdm",
    "greetd",
    "gdm-password",
    "gdm-launch-environment",
    "plasmalogin",
    "cosmic-greeter",
    "ly",
    "lemurs",
    "lxdm",
];

pub fn classify_pam_service(service: Option<&str>) -> AuthSurface {
    let service = service.map(|service| {
        Path::new(service.trim())
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(service.trim())
    });
    match service {
        None | Some("") => AuthSurface::Direct,
        Some(name) if ELEVATION_SERVICES.contains(&name) => AuthSurface::Elevation,
        Some(name) if LOGIN_SERVICES.contains(&name) => AuthSurface::Login,
        _ => AuthSurface::ScreenLock,
    }
}

fn default_start_delay_scope() -> String {
    "screen_lock".to_string()
}

#[derive(Serialize, Clone, Debug)]
pub struct AuthConfig {
    pub abort_if_ssh: bool,
    /// Remote hosts (logind `RemoteHost`) whose sessions do not count as "you have a remote
    /// session open" for elevation prompts. `"*"` matches every remote session.
    pub ssh_trusted_hosts: Vec<String>,
    pub abort_if_lid_closed: bool,
    pub abort_before_first_resume: bool,
    pub require_confirmation_lock_screen: bool,
    pub require_confirmation_elevation: bool,
    pub require_attention: bool,
    pub prewarm_ir_on_resume: bool,
    pub resume_grace_ms: u64,
    pub start_delay_ms: u64,
    pub start_delay_scope: String,
}

#[derive(Deserialize)]
struct AuthConfigFile {
    #[serde(default = "default_true")]
    abort_if_ssh: bool,
    #[serde(default)]
    ssh_trusted_hosts: Vec<String>,
    #[serde(default = "default_true")]
    abort_if_lid_closed: bool,
    #[serde(default = "default_false")]
    abort_before_first_resume: bool,
    #[serde(default)]
    require_confirmation: Option<bool>,
    #[serde(default)]
    require_confirmation_lock_screen: Option<bool>,
    #[serde(default)]
    require_confirmation_elevation: Option<bool>,
    #[serde(default = "default_false")]
    require_attention: bool,
    #[serde(default = "default_false")]
    prewarm_ir_on_resume: bool,
    #[serde(default = "default_resume_grace_ms")]
    resume_grace_ms: u64,
    #[serde(default = "default_start_delay_ms")]
    start_delay_ms: u64,
    #[serde(default = "default_start_delay_scope")]
    start_delay_scope: String,
}

impl<'de> Deserialize<'de> for AuthConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let file = AuthConfigFile::deserialize(deserializer)?;
        let legacy = file.require_confirmation;

        Ok(Self {
            abort_if_ssh: file.abort_if_ssh,
            ssh_trusted_hosts: file.ssh_trusted_hosts,
            abort_if_lid_closed: file.abort_if_lid_closed,
            abort_before_first_resume: file.abort_before_first_resume,
            require_confirmation_lock_screen: file
                .require_confirmation_lock_screen
                .or(legacy)
                .unwrap_or(false),
            require_confirmation_elevation: file
                .require_confirmation_elevation
                .or(legacy)
                .unwrap_or(true),
            require_attention: file.require_attention,
            prewarm_ir_on_resume: file.prewarm_ir_on_resume,
            resume_grace_ms: file.resume_grace_ms,
            start_delay_ms: file.start_delay_ms,
            start_delay_scope: file.start_delay_scope,
        })
    }
}

fn default_false() -> bool {
    false
}

fn default_resume_grace_ms() -> u64 {
    0
}

fn default_start_delay_ms() -> u64 {
    0
}

impl AuthConfig {
    pub fn prewarms_ir_on_resume(&self) -> bool {
        self.prewarm_ir_on_resume && self.resume_grace_ms == 0
    }

    /// Whether a remote session from `host` (logind's `RemoteHost`) is left out of the
    /// open-remote-session check for elevation prompts.
    pub fn trusts_ssh_host(&self, host: &str) -> bool {
        self.ssh_trusted_hosts
            .iter()
            .any(|entry| !entry.is_empty() && (entry == "*" || entry == host))
    }

    pub fn requires_confirmation(&self, surface: AuthSurface) -> bool {
        match surface {
            AuthSurface::Elevation => self.require_confirmation_elevation,
            AuthSurface::ScreenLock | AuthSurface::Login => self.require_confirmation_lock_screen,
            AuthSurface::Direct => false,
        }
    }

    pub fn start_delay_scope(&self) -> &str {
        match self.start_delay_scope.as_str() {
            "screen_lock" => "screen_lock",
            "" | "all" => "all",
            other => {
                warn!("Invalid start delay scope {other:?}; delaying every auth");
                "all"
            }
        }
    }

    fn start_delay_applies_to(&self, surface: AuthSurface) -> bool {
        if surface == AuthSurface::Direct {
            return false;
        }
        match self.start_delay_scope() {
            "screen_lock" => surface == AuthSurface::ScreenLock,
            _ => true,
        }
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        for (name, value) in [
            ("start_delay_ms", self.start_delay_ms),
            ("resume_grace_ms", self.resume_grace_ms),
        ] {
            if value > MAX_AUTH_DELAY_MS {
                anyhow::bail!("auth.{name} must be at most {MAX_AUTH_DELAY_MS}, got {value}");
            }
        }
        Ok(())
    }

    pub fn clamp_delays(&mut self) {
        self.start_delay_ms = self.start_delay_ms.min(MAX_AUTH_DELAY_MS);
        self.resume_grace_ms = self.resume_grace_ms.min(MAX_AUTH_DELAY_MS);
    }

    pub fn effective_start_delay_ms(&self, resumed: bool, surface: AuthSurface) -> u64 {
        self.start_delay_after_lock_ms(resumed, surface, None)
    }

    /// Milliseconds still owed on the start delay, measured from the lock.
    pub fn start_delay_after_lock_ms(
        &self,
        resumed: bool,
        surface: AuthSurface,
        lock_elapsed_ms: Option<u64>,
    ) -> u64 {
        let start_delay_ms = self.start_delay_ms.min(MAX_AUTH_DELAY_MS);
        let start = if self.start_delay_applies_to(surface) {
            match lock_elapsed_ms {
                Some(elapsed) => start_delay_ms.saturating_sub(elapsed),
                None => start_delay_ms,
            }
        } else {
            0
        };
        if resumed {
            start.max(self.resume_grace_ms.min(MAX_AUTH_DELAY_MS))
        } else {
            start
        }
    }

    pub fn start_delay_scope_index_for_value(value: &str) -> u32 {
        index_of(&START_DELAY_SCOPE_OPTIONS, value, 0)
    }

    pub fn start_delay_scope_from_index(index: usize) -> String {
        value_at(&START_DELAY_SCOPE_OPTIONS, index, "all").to_string()
    }
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct EnrollmentConfig {
    #[serde(default = "default_max_templates")]
    pub max_templates: u32,
    #[serde(default = "default_enrollment_min_face_size_ratio")]
    pub min_face_size_ratio: f64,
}

fn default_max_templates() -> u32 {
    2
}

fn default_enrollment_min_face_size_ratio() -> f64 {
    DEFAULT_ENROLLMENT_MIN_FACE_SIZE_RATIO
}

impl EnrollmentConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if !self.min_face_size_ratio.is_finite()
            || !(MIN_ENROLLMENT_FACE_SIZE_RATIO..=MAX_ENROLLMENT_FACE_SIZE_RATIO)
                .contains(&self.min_face_size_ratio)
        {
            anyhow::bail!(
                "enrollment.min_face_size_ratio must be between {} and {}, got {}",
                MIN_ENROLLMENT_FACE_SIZE_RATIO,
                MAX_ENROLLMENT_FACE_SIZE_RATIO,
                self.min_face_size_ratio
            );
        }
        Ok(())
    }

    pub fn effective_min_face_size_ratio(&self) -> f32 {
        if self.validate().is_ok() {
            self.min_face_size_ratio as f32
        } else {
            DEFAULT_ENROLLMENT_MIN_FACE_SIZE_RATIO as f32
        }
    }
}

impl Default for EnrollmentConfig {
    fn default() -> Self {
        Self {
            max_templates: default_max_templates(),
            min_face_size_ratio: default_enrollment_min_face_size_ratio(),
        }
    }
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            abort_if_ssh: true,
            ssh_trusted_hosts: Vec::new(),
            abort_if_lid_closed: true,
            abort_before_first_resume: false,
            require_confirmation_lock_screen: false,
            require_confirmation_elevation: true,
            require_attention: false,
            prewarm_ir_on_resume: false,
            resume_grace_ms: default_resume_grace_ms(),
            start_delay_ms: default_start_delay_ms(),
            start_delay_scope: default_start_delay_scope(),
        }
    }
}

impl Default for CameraConfig {
    fn default() -> Self {
        Self {
            rgb: default_rgb_device(),
            allow_nonphysical_rgb: false,
            allow_untrusted_rgb_writers: false,
            ir: String::new(),
            emitter_enabled: false,
            dark_luma_threshold: default_dark_luma_threshold(),
            parallel_capture: default_parallel_capture(),
            ir_frame_width: None,
            ir_frame_height: None,
            ir_source_marker: None,
            ir_source_driver: None,
            auto_rotate: true,
            fallback: Vec::new(),
        }
    }
}

const OPTIONAL_CONFIG_KEYS: [(&str, &str); 5] = [
    ("cameras", "ir_frame_width"),
    ("cameras", "ir_frame_height"),
    ("cameras", "ir_source_marker"),
    ("cameras", "ir_source_driver"),
    ("cameras", "fallback"),
];

const IR_FRAME_SIZE_KEY: &str = "cameras.ir_frame_size";
const IR_FRAME_DIMENSION_KEYS: [&str; 2] = ["cameras.ir_frame_width", "cameras.ir_frame_height"];
const IR_FRAME_SIZE_AUTO: &str = "auto";

const CAMERA_SYSTEM_KEYS: [&str; 7] = [
    "rgb",
    "ir",
    "ir_frame_width",
    "ir_frame_height",
    "emitter_enabled",
    "ir_source_marker",
    "ir_source_driver",
];

const PRESET_RESOLVED_KEYS: [&str; 5] = [
    "security.detector",
    "security.recognizer",
    "security.rgb_threshold",
    "security.ir_threshold",
    "security.hybrid_policy",
];

const FILE_ONLY_CONFIG_KEYS: [&str; 10] = [
    "auth.require_attention",
    "auth.prewarm_ir_on_resume",
    "liveness.ir_model",
    "liveness.ir_threshold",
    "cameras.auto_rotate",
    "cameras.allow_nonphysical_rgb",
    "cameras.allow_untrusted_rgb_writers",
    "cameras.ir_source_marker",
    "cameras.ir_source_driver",
    "cameras.fallback",
];
const FILE_ONLY_CONFIG_SECTIONS: [&str; 1] = ["duress"];

const LEGACY_CONFIG_KEYS: [&str; 3] = [
    "security.threshold",
    "auth.require_confirmation",
    "liveness.max_frames",
];

pub fn migrate_legacy_config_contents(contents: &str) -> Option<String> {
    let mut doc: toml_edit::DocumentMut = contents.parse().ok()?;
    let mut changed = false;
    if let Some(liveness) = doc.get_mut("liveness").and_then(|item| item.as_table_mut())
        && let Some(frames) = liveness
            .get("max_frames")
            .and_then(|item| item.as_integer())
    {
        let seconds = if frames == 40 {
            DEFAULT_LIVENESS_MAX_SECONDS
        } else {
            ((frames as f64 / DEFAULT_CAMERA_FPS) * 100.0).round() / 100.0
        };
        liveness.remove("max_frames");
        liveness.insert("max_seconds", toml_edit::value(seconds));
        changed = true;
    }
    let unversioned = doc.get("version").is_none();
    if unversioned
        && let Some(cameras) = doc
            .get_mut("cameras")
            .and_then(|item| item.as_table_like_mut())
        && cameras
            .get("parallel_capture")
            .and_then(|item| item.as_str())
            == Some("never")
    {
        cameras.insert("parallel_capture", toml_edit::value("auto"));
        changed = true;
    }
    if changed && unversioned {
        doc.insert("version", toml_edit::value(i64::from(CONFIG_VERSION)));
    }
    changed.then(|| doc.to_string())
}

pub fn unknown_config_keys(contents: &str) -> Vec<String> {
    let Ok(known_doc) = toml_edit::ser::to_document(&Config::default()) else {
        return Vec::new();
    };
    let Ok(actual_doc) = contents.parse::<toml_edit::DocumentMut>() else {
        return Vec::new();
    };

    let mut unknown = Vec::new();
    for (table_name, table_item) in actual_doc.as_table().iter() {
        let Some(known_sub_item) = known_doc.as_table().get(table_name) else {
            unknown.push(table_name.to_string());
            continue;
        };
        let Some(actual_table) = table_item.as_table() else {
            continue;
        };
        for (key, _) in actual_table.iter() {
            let is_known = match known_sub_item {
                toml_edit::Item::Table(t) => t.contains_key(key),
                toml_edit::Item::Value(toml_edit::Value::InlineTable(t)) => t.contains_key(key),
                _ => false,
            };
            let path = format!("{table_name}.{key}");
            let is_optional = OPTIONAL_CONFIG_KEYS.contains(&(table_name, key));
            if !is_known && !is_optional && !LEGACY_CONFIG_KEYS.contains(&path.as_str()) {
                unknown.push(path);
            }
        }
        if table_name == "cameras" {
            unknown.extend(unknown_fallback_keys(actual_table.get("fallback")));
        }
    }
    unknown.sort();
    unknown
}

fn unknown_fallback_keys(fallback: Option<&toml_edit::Item>) -> Vec<String> {
    let keys: Vec<Vec<String>> = match fallback {
        Some(toml_edit::Item::ArrayOfTables(entries)) => entries
            .iter()
            .map(|entry| entry.iter().map(|(key, _)| key.to_string()).collect())
            .collect(),
        Some(toml_edit::Item::Value(toml_edit::Value::Array(entries))) => entries
            .iter()
            .filter_map(toml_edit::Value::as_inline_table)
            .map(|entry| entry.iter().map(|(key, _)| key.to_string()).collect())
            .collect(),
        _ => Vec::new(),
    };
    keys.into_iter()
        .enumerate()
        .flat_map(|(index, entry)| {
            entry
                .into_iter()
                .filter(|key| !CAMERA_SYSTEM_KEYS.contains(&key.as_str()))
                .map(move |key| format!("cameras.fallback[{index}].{key}"))
        })
        .collect()
}

fn create_temp_config_file(
    parent: &Path,
    file_name: &str,
) -> std::io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new()
        .prefix(&format!(".{file_name}."))
        .suffix(".tmp")
        .permissions(std::fs::Permissions::from_mode(0o600))
        .tempfile_in(parent)
}

/// Replacement succeeded, but its directory could not be synchronized.
/// Callers must not assume that the old configuration is still on disk.
#[derive(Debug)]
pub struct ConfigCommitUncertain(pub std::io::Error);

impl std::fmt::Display for ConfigCommitUncertain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "config replaced but directory sync failed: {}", self.0)
    }
}

impl std::error::Error for ConfigCommitUncertain {}

fn replace_file_atomically(path: &Path, contents: &str) -> std::io::Result<()> {
    let parent = persist_file_atomically(path, contents)?;
    std::fs::File::open(parent)?.sync_all()
}

fn persist_file_atomically<'a>(path: &'a Path, contents: &str) -> std::io::Result<&'a Path> {
    let parent = path
        .parent()
        .map(|parent| {
            if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            }
        })
        .ok_or_else(|| std::io::Error::other("config path must have a parent directory"))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| std::io::Error::other("config path must have a valid file name"))?;
    let mode = std::fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o777)
        .unwrap_or(DEFAULT_CONFIG_MODE);

    let mut file = create_temp_config_file(parent, file_name)?;
    file.write_all(contents.as_bytes())
        .and_then(|_| file.flush())?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(mode))?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(parent)
}

fn is_file_only(section: &str, key: &str) -> bool {
    FILE_ONLY_CONFIG_KEYS.contains(&key) || FILE_ONLY_CONFIG_SECTIONS.contains(&section)
}

fn setting_values(config: &Config) -> anyhow::Result<std::collections::BTreeMap<String, String>> {
    let doc = toml_edit::ser::to_document(config)?;
    let mut values = std::collections::BTreeMap::new();
    for (section, item) in doc.iter() {
        let Some(table) = item.as_table_like() else {
            continue;
        };
        for (leaf, item) in table.iter() {
            let key = format!("{section}.{leaf}");
            if let Some(value) = item.as_value()
                && !is_file_only(section, &key)
            {
                values.insert(key, value.to_string().trim().to_string());
            }
        }
    }
    Ok(values)
}

impl Config {
    pub fn load() -> anyhow::Result<Self> {
        Self::load_from(CONFIG_PATH)
    }

    pub fn to_toml(&self) -> anyhow::Result<String> {
        Ok(toml_edit::ser::to_string_pretty(self)?)
    }

    pub fn knows_setting_root(&self, key: &str) -> bool {
        let root = key.split('.').next().unwrap_or(key);
        toml_edit::ser::to_document(self).is_ok_and(|doc| doc.get(root).is_some())
    }

    pub fn resolved_view(&self) -> Config {
        let mut view = self.clone();
        if view.security.level != "custom" {
            let form = self.security.custom_form();
            view.security.detector = form.detector;
            view.security.recognizer = form.recognizer;
            view.security.rgb_threshold = form.rgb_threshold;
            view.security.ir_threshold = form.ir_threshold;
            view.security.hybrid_policy = form.hybrid_policy;
        }
        view
    }

    pub fn preset_overrides(&self, key: &str) -> bool {
        self.security.level != "custom" && PRESET_RESOLVED_KEYS.contains(&key)
    }

    pub fn get_key(&self, key: &str) -> anyhow::Result<String> {
        self.resolved_view().get_stored_key(key)
    }

    pub fn get_stored_key(&self, key: &str) -> anyhow::Result<String> {
        let size = self.cameras.ir_frame_size();
        if key == IR_FRAME_SIZE_KEY {
            return Ok(size.map_or_else(
                || IR_FRAME_SIZE_AUTO.to_string(),
                |(width, height)| format!("{width}x{height}"),
            ));
        }
        if size.is_none() && IR_FRAME_DIMENSION_KEYS.contains(&key) {
            return Ok(IR_FRAME_SIZE_AUTO.to_string());
        }
        let doc = toml_edit::ser::to_document(self)?;
        let mut item = doc.as_item();
        for part in key.split('.') {
            item = item
                .get(part)
                .ok_or_else(|| anyhow::anyhow!("unknown setting `{key}`"))?;
        }
        let value = item.as_value().filter(|_| !item.is_table_like());
        let Some(value) = value else {
            anyhow::bail!(
                "`{key}` is a section; ask for one of its settings, such as `{key}.<name>`"
            );
        };
        Ok(match value.as_str() {
            Some(text) => text.to_string(),
            None => value.to_string().trim().to_string(),
        })
    }

    fn requested_ir_frame_size(
        &self,
        key: &str,
        raw: &str,
    ) -> anyhow::Result<Option<Option<(u32, u32)>>> {
        let whole_size = key == IR_FRAME_SIZE_KEY;
        if !whole_size && !IR_FRAME_DIMENSION_KEYS.contains(&key) {
            return Ok(None);
        }
        if raw == IR_FRAME_SIZE_AUTO {
            return Ok(Some(None));
        }
        if whole_size {
            let size = raw
                .split_once('x')
                .and_then(|(width, height)| Some((width.parse().ok()?, height.parse().ok()?)));
            return match size {
                Some(size) => Ok(Some(Some(size))),
                None => anyhow::bail!(
                    "`{key}` takes WIDTHxHEIGHT, for example 640x480, or {IR_FRAME_SIZE_AUTO}"
                ),
            };
        }
        if self.cameras.ir_frame_size().is_none() {
            anyhow::bail!(
                "the IR frame size is automatic; set the width and height together with \
                 `gaze config set {IR_FRAME_SIZE_KEY} 640x480`"
            );
        }
        Ok(None)
    }

    pub fn with_key(&self, key: &str, raw: &str) -> anyhow::Result<Config> {
        let (section, leaf) = key
            .rsplit_once('.')
            .ok_or_else(|| anyhow::anyhow!("use section.setting, for example `security.level`"))?;
        if is_file_only(section, key) {
            anyhow::bail!("`{key}` can only be set in {CONFIG_PATH}; edit it and restart gazed");
        }
        if let Some(size) = self.requested_ir_frame_size(key, raw.trim())? {
            let mut config = self.clone();
            config.cameras.set_ir_frame_size(size);
            config.cameras.validate()?;
            return Ok(config);
        }
        let mut doc = toml_edit::ser::to_document(self)?;
        let mut table = doc.as_item_mut();
        for part in section.split('.') {
            table = table
                .get_mut(part)
                .ok_or_else(|| anyhow::anyhow!("unknown setting `{key}`"))?;
        }
        let table = table
            .as_table_like_mut()
            .ok_or_else(|| anyhow::anyhow!("unknown setting `{key}`"))?;
        let current = table
            .get(leaf)
            .and_then(toml_edit::Item::as_value)
            .ok_or_else(|| anyhow::anyhow!("unknown setting `{key}`"))?;
        let raw = raw.trim();
        let value = match current {
            _ if key == "cameras.rgb" => {
                if raw.starts_with('[') {
                    let sources: CameraConfig = toml_edit::de::from_str(&format!("rgb = {raw}"))
                        .map_err(|e| anyhow::anyhow!("invalid value for `{key}`: {e}"))?;
                    toml_edit::ser::to_document(&sources)?["rgb"].clone()
                } else {
                    toml_edit::value(raw)
                }
            }
            toml_edit::Value::Boolean(_) => toml_edit::value(
                raw.parse::<bool>()
                    .map_err(|_| anyhow::anyhow!("`{key}` takes true or false"))?,
            ),
            toml_edit::Value::Integer(_) => toml_edit::value(
                raw.parse::<i64>()
                    .map_err(|_| anyhow::anyhow!("`{key}` takes a whole number"))?,
            ),
            toml_edit::Value::Float(_) => toml_edit::value(
                raw.parse::<f64>()
                    .map_err(|_| anyhow::anyhow!("`{key}` takes a number"))?,
            ),
            toml_edit::Value::String(_) => toml_edit::value(raw),
            _ => anyhow::bail!("`{key}` cannot be set from the command line; edit {CONFIG_PATH}"),
        };
        table.insert(leaf, value);
        let mut config: Config = toml_edit::de::from_document(doc)
            .map_err(|e| anyhow::anyhow!("invalid value for `{key}`: {e}"))?;
        if key == "security.level" && config.security.level == "custom" {
            config.security.fill_custom_gaps_from(&self.security);
        }
        config.security.validate()?;
        if let Some(field) = key.strip_prefix("security.") {
            config.security.validate_custom_field(field)?;
        }
        config.enrollment.validate()?;
        config.inference.validate()?;
        config.liveness.validate()?;
        config.cameras.validate()?;
        config.duress.validate()?;
        config.auth.validate()?;
        Ok(config)
    }

    pub fn changes_since(&self, base: &Config) -> anyhow::Result<Vec<(String, String)>> {
        let (before, after) = (setting_values(base)?, setting_values(self)?);
        let keys: std::collections::BTreeSet<&String> = before.keys().chain(after.keys()).collect();
        Ok(keys
            .into_iter()
            .filter(|key| before.get(*key) != after.get(*key))
            .map(|key| (key.clone(), after.get(key).cloned().unwrap_or_default()))
            .collect())
    }

    pub fn with_changes(&self, changes: &[(String, String)]) -> anyhow::Result<Config> {
        let mut doc = toml_edit::ser::to_document(self)?;
        for (key, raw) in changes {
            let unknown = || anyhow::anyhow!("unknown setting `{key}`");
            let (section, leaf) = key.split_once('.').ok_or_else(unknown)?;
            if is_file_only(section, key) {
                anyhow::bail!(
                    "`{key}` can only be set in {CONFIG_PATH}; edit it and restart gazed"
                );
            }
            let table = doc
                .get_mut(section)
                .and_then(|item| item.as_table_like_mut())
                .ok_or_else(unknown)?;
            let optional = OPTIONAL_CONFIG_KEYS.contains(&(section, leaf));
            if !optional && !table.contains_key(leaf) {
                return Err(unknown());
            }
            if raw.is_empty() && optional {
                table.remove(leaf);
                continue;
            }
            let value: toml_edit::Value = raw
                .parse()
                .map_err(|e| anyhow::anyhow!("invalid value for `{key}`: {e}"))?;
            table.insert(leaf, toml_edit::value(value));
        }
        toml_edit::de::from_document(doc).map_err(|e| anyhow::anyhow!("invalid settings: {e}"))
    }

    pub fn migrate_file(path: &str) {
        let Ok(contents) = std::fs::read_to_string(path) else {
            return;
        };
        let Some(migrated) = migrate_legacy_config_contents(&contents) else {
            return;
        };
        match replace_file_atomically(Path::new(path), &migrated) {
            Ok(()) => info!("Migrated legacy configuration in {path}"),
            Err(e) => warn!("Failed to write migrated config to {path}: {e}"),
        }
    }

    pub fn load_from(path: &str) -> anyhow::Result<Self> {
        if Path::new(path).exists() {
            let contents = std::fs::read_to_string(path)?;
            let contents = migrate_legacy_config_contents(&contents).unwrap_or(contents);
            let mut config: Config = toml_edit::de::from_str(&contents)?;
            for key in unknown_config_keys(&contents) {
                warn!(
                    "{path} sets {key}, which Gaze does not read; it has no effect and is probably a typo"
                );
            }
            // Keep startup available for an invalid level: warn and let the total
            // accessors fall back. `set_config` rejects invalid admin input earlier.
            if let Err(e) = config.security.validate() {
                warn!("{e}; using safe fallbacks for invalid security fields");
            }
            if let Err(e) = config.enrollment.validate() {
                warn!("{e}; using the default enrollment face-size ratio");
            }
            if let Err(e) = config.inference.validate() {
                warn!("{e}; inference configuration will be checked when models load");
            }
            if let Err(e) = config.liveness.validate() {
                warn!("{e}; using the default liveness settings");
            }
            if let Err(e) = config.cameras.validate() {
                warn!("{e}; using the default for the invalid camera setting");
            }
            if let Err(e) = config.auth.validate() {
                warn!("{e}; using {MAX_AUTH_DELAY_MS} ms instead");
                config.auth.clamp_delays();
            }
            if let Err(e) = config.duress.validate() {
                warn!(
                    "{e}; an invalid duress.closed_threshold uses the default and duress.hold_ms is capped at {MAX_DURESS_HOLD_MS}"
                );
            }
            Ok(config)
        } else {
            Ok(Config::default())
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        self.save_to(CONFIG_PATH)
    }

    pub fn save_to(&self, path: &str) -> anyhow::Result<()> {
        let path = Path::new(path);
        let existing = std::fs::read_to_string(path).ok();
        let encoded = match self.rewrite_preserving_comments(existing.as_deref()) {
            Some(encoded) => encoded,
            None => {
                toml_edit::ser::to_string_pretty(self).context("failed to encode the config")?
            }
        };
        let parent = persist_file_atomically(path, &encoded)
            .with_context(|| format!("failed to replace config file: {}", path.display()))?;
        std::fs::File::open(parent)
            .and_then(|dir| dir.sync_all())
            .map_err(ConfigCommitUncertain)?;
        Ok(())
    }

    fn rewrite_preserving_comments(&self, existing: Option<&str>) -> Option<String> {
        let mut doc = existing?.parse::<toml_edit::DocumentMut>().ok()?;
        let desired_doc = toml_edit::ser::to_document(self).ok()?;
        if !merge_into_toml_table(doc.as_table_mut(), desired_doc.as_table()) {
            return None;
        }
        for (table, key) in OPTIONAL_CONFIG_KEYS {
            let unset = desired_doc
                .get(table)
                .and_then(|item| item.as_table_like())
                .is_none_or(|desired| !desired.contains_key(key));
            if unset
                && let Some(target) = doc.get_mut(table).and_then(|item| item.as_table_like_mut())
            {
                target.remove(key);
            }
        }
        Some(doc.to_string())
    }
}

fn merge_table_like(target: &mut toml_edit::Table, key: &str, val: &toml_edit::Value) -> bool {
    match val {
        toml_edit::Value::Array(entries)
            if !entries.is_empty() && entries.iter().all(toml_edit::Value::is_inline_table) =>
        {
            let tables = entries
                .iter()
                .filter_map(toml_edit::Value::as_inline_table)
                .map(|entry| entry.clone().into_table())
                .collect::<Vec<_>>();
            return merge_array_of_tables(target, key, &tables);
        }
        toml_edit::Value::InlineTable(sub_inline) => {
            if !target.contains_key(key) {
                target.insert(key, toml_edit::Item::Table(toml_edit::Table::new()));
            }
            let Some(sub_target) = target.get_mut(key).and_then(|item| item.as_table_mut()) else {
                return false;
            };
            for (sub_key, sub_val) in sub_inline.iter() {
                if !merge_table_like(sub_target, sub_key, sub_val) {
                    return false;
                }
            }
        }
        scalar => match target.get_mut(key).and_then(|item| item.as_value_mut()) {
            Some(slot) => {
                let decor = slot.decor().clone();
                *slot = scalar.clone();
                *slot.decor_mut() = decor;
            }
            None => {
                target.insert(key, toml_edit::value(scalar.clone()));
            }
        },
    }
    true
}

fn merge_array_of_tables(
    target: &mut toml_edit::Table,
    key: &str,
    desired: &[toml_edit::Table],
) -> bool {
    if !target
        .get(key)
        .is_some_and(toml_edit::Item::is_array_of_tables)
    {
        target.insert(
            key,
            toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new()),
        );
    }
    let Some(tables) = target
        .get_mut(key)
        .and_then(toml_edit::Item::as_array_of_tables_mut)
    else {
        return false;
    };
    while tables.len() > desired.len() {
        tables.remove(tables.len() - 1);
    }
    for (index, entry) in desired.iter().enumerate() {
        if index == tables.len() {
            tables.push(toml_edit::Table::new());
        }
        let Some(table) = tables.get_mut(index) else {
            return false;
        };
        table.retain(|existing, _| entry.contains_key(existing));
        if !merge_into_toml_table(table, entry) {
            return false;
        }
    }
    true
}

fn merge_into_toml_table(target: &mut toml_edit::Table, desired: &toml_edit::Table) -> bool {
    for (key, value) in desired.iter() {
        match value {
            toml_edit::Item::ArrayOfTables(entries) => {
                let tables = entries.iter().cloned().collect::<Vec<_>>();
                if !merge_array_of_tables(target, key, &tables) {
                    return false;
                }
            }
            toml_edit::Item::Table(sub_table) => {
                if !target.contains_key(key) {
                    target.insert(key, toml_edit::Item::Table(toml_edit::Table::new()));
                }
                let Some(sub_target) = target.get_mut(key).and_then(|item| item.as_table_mut())
                else {
                    return false;
                };
                if !merge_into_toml_table(sub_target, sub_table) {
                    return false;
                }
            }
            toml_edit::Item::Value(val) => {
                if !merge_table_like(target, key, val) {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_setting_root_matches_top_level_sections_only() {
        let config = Config::default();
        assert!(config.knows_setting_root("security.level"));
        assert!(config.knows_setting_root("security"));
        assert!(config.knows_setting_root("security.not_a_real_leaf"));
        assert!(!config.knows_setting_root("nosuch.key"));
        assert!(!config.knows_setting_root(""));
    }

    #[test]
    fn rgb_sources_accept_strings_and_ordered_lists_and_preserve_their_shape() {
        for value in [
            r#""primary""#,
            r#"["usb:046d:081b", "primary"]"#,
            r#"["/dev/video4"]"#,
            "[]",
            r#""""#,
        ] {
            let config: Config =
                toml_edit::de::from_str(&format!("[cameras]\nrgb = {value}")).unwrap();
            let saved = config.to_toml().unwrap();
            let loaded: Config = toml_edit::de::from_str(&saved).unwrap();
            assert_eq!(loaded.cameras.rgb, config.cameras.rgb);
            assert_eq!(saved.contains("rgb = ["), value.starts_with('['));
        }
        let defaults: Config = toml_edit::de::from_str("[cameras]").unwrap();
        assert_eq!(
            defaults.cameras.rgb,
            CameraSources::Single("primary".into())
        );
        for value in ["42", "true", r#"["primary", 42]"#] {
            assert!(
                toml_edit::de::from_str::<Config>(&format!("[cameras]\nrgb = {value}")).is_err()
            );
        }
    }

    #[test]
    fn rgb_sources_trim_and_ignore_empty_entries() {
        let sources =
            CameraSources::Ordered(vec![" ".into(), " usb:046d:081b ".into(), "primary".into()]);
        assert_eq!(
            sources.iter().collect::<Vec<_>>(),
            ["usb:046d:081b", "primary"]
        );
        assert!(!sources.is_empty());
        assert!(CameraSources::Ordered(vec![" ".into()]).is_empty());
        assert!(CameraSources::Ordered(vec![]).is_empty());
        assert!(CameraSources::from(" ").is_empty());
    }

    #[test]
    fn rgb_fallback_lists_can_be_set_and_replaced_from_the_cli() {
        let config = Config::default()
            .with_key("cameras.rgb", r#"["usb:046d:081b", "primary"]"#)
            .unwrap();
        assert_eq!(
            config.cameras.rgb.iter().collect::<Vec<_>>(),
            ["usb:046d:081b", "primary"]
        );
        let replaced = config.with_key("cameras.rgb", "primary").unwrap();
        assert_eq!(replaced.cameras.rgb, CameraSources::from("primary"));
        assert!(
            config
                .with_key("cameras.rgb", r#"["primary", 42]"#)
                .is_err()
        );
    }

    #[test]
    fn saving_rgb_fallback_lists_preserves_comments() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        std::fs::write(
            &path,
            "[cameras]\n# prefer the dock\nrgb = \"primary\" # camera\n",
        )
        .unwrap();
        let mut config = Config::load_from(path.to_str().unwrap()).unwrap();
        config.cameras.rgb = CameraSources::Ordered(vec!["usb:046d:081b".into(), "primary".into()]);
        config.save_to(path.to_str().unwrap()).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("# prefer the dock"));
        assert!(saved.contains("# camera"));
        assert_eq!(
            Config::load_from(path.to_str().unwrap())
                .unwrap()
                .cameras
                .rgb,
            config.cameras.rgb
        );
    }

    const SURFACE_CAMERAS: &str = "[cameras]\n\
        rgb = \"usb:045e:0990\"\n\
        ir = \"/dev/video2\"\n\
        emitter_enabled = true\n\
        dark_luma_threshold = 40\n\
        ir_frame_width = 340\n\
        ir_frame_height = 340\n\
        \n\
        # rear cameras when the screen is flipped\n\
        [[cameras.fallback]]\n\
        rgb = \"usb:045e:0991\" # rear\n\
        ir = \"/dev/video6\"\n";

    #[test]
    fn fallback_systems_follow_the_primary_and_share_only_the_common_keys() {
        let config: Config = toml_edit::de::from_str(SURFACE_CAMERAS).unwrap();
        config.cameras.validate().unwrap();
        let systems = config.cameras.systems();
        assert_eq!(systems.len(), 2);
        assert!(systems.iter().all(|system| system.fallback.is_empty()));

        assert_eq!(systems[0].rgb, "usb:045e:0990".into());
        assert_eq!(systems[0].ir, "/dev/video2");
        assert!(systems[0].emitter_enabled);
        assert_eq!(systems[0].ir_frame_size(), Some((340, 340)));

        assert_eq!(systems[1].rgb, "usb:045e:0991".into());
        assert_eq!(systems[1].ir, "/dev/video6");
        assert!(!systems[1].emitter_enabled);
        assert_eq!(systems[1].ir_frame_size(), None);
        assert_eq!(systems[1].dark_luma_threshold, 40);
        assert_eq!(config.cameras.fallback_budget(), CAMERA_FALLBACK_BUDGET);
        assert!(unknown_config_keys(SURFACE_CAMERAS).is_empty());
    }

    #[test]
    fn a_fallback_entry_does_not_borrow_the_primary_cameras() {
        let config: Config = toml_edit::de::from_str(
            "[cameras]\nir = \"/dev/video2\"\n[[cameras.fallback]]\nir = \"/dev/video6\"\n",
        )
        .unwrap();
        let systems = config.cameras.systems();
        assert_eq!(systems[0].rgb, DEFAULT_RGB_CAMERA.into());
        assert!(systems[1].rgb.is_empty());

        let ir_only_primary = CameraConfig {
            rgb: "".into(),
            fallback: vec![CameraSystem {
                rgb: "primary".into(),
                ir: "/dev/video6".into(),
                ir_frame_width: None,
                ir_frame_height: None,
                emitter_enabled: false,
                ir_source_marker: None,
                ir_source_driver: None,
            }],
            ..CameraConfig::default()
        };
        assert!(ir_only_primary.has_ir());
        assert!(ir_only_primary.has_rgb());
        assert!(!CameraConfig::default().has_ir());
        assert!(CameraConfig::default().has_rgb());
        let no_cameras = CameraConfig {
            rgb: "".into(),
            ..CameraConfig::default()
        };
        assert!(!no_cameras.has_rgb());
    }

    #[test]
    fn invalid_fallback_entries_are_rejected_and_skipped() {
        let empty = CameraSystem {
            rgb: "".into(),
            ir: " ".into(),
            ir_frame_width: None,
            ir_frame_height: None,
            emitter_enabled: false,
            ir_source_marker: None,
            ir_source_driver: None,
        };
        let usable = CameraSystem {
            ir: "/dev/video6".into(),
            ..empty.clone()
        };

        let cameras = CameraConfig {
            fallback: vec![empty.clone(), usable.clone()],
            ..CameraConfig::default()
        };
        assert!(cameras.validate().is_err());
        assert_eq!(cameras.systems().len(), 2);

        let half_size = CameraConfig {
            fallback: vec![CameraSystem {
                ir_frame_width: Some(340),
                ..usable.clone()
            }],
            ..CameraConfig::default()
        };
        assert!(half_size.validate().is_err());

        let too_many = CameraConfig {
            fallback: vec![usable; MAX_CAMERA_FALLBACKS + 1],
            ..CameraConfig::default()
        };
        assert!(too_many.validate().is_err());
        assert_eq!(too_many.systems().len(), MAX_CAMERA_FALLBACKS + 1);
        assert_eq!(
            too_many.fallback_budget(),
            CAMERA_FALLBACK_BUDGET * MAX_CAMERA_FALLBACKS as u32
        );
    }

    #[test]
    fn fallback_systems_are_file_only_and_survive_a_dbus_save() {
        let config: Config = toml_edit::de::from_str(SURFACE_CAMERAS).unwrap();
        assert!(config.with_key("cameras.fallback", "[]").is_err());

        let mut requested = CameraConfig::default();
        requested.inherit_fallback(&config.cameras);
        assert_eq!(requested.fallback, config.cameras.fallback);
    }

    #[test]
    fn saving_keeps_fallback_tables_and_their_comments() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        std::fs::write(&path, SURFACE_CAMERAS).unwrap();

        let mut config = Config::load_from(path.to_str().unwrap()).unwrap();
        config.cameras.dark_luma_threshold = 25;
        config.cameras.fallback[0].emitter_enabled = true;
        config.save_to(path.to_str().unwrap()).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("[[cameras.fallback]]"), "{saved}");
        assert!(
            saved.contains("# rear cameras when the screen is flipped"),
            "{saved}"
        );
        assert!(saved.contains("# rear"), "{saved}");
        let loaded = Config::load_from(path.to_str().unwrap()).unwrap();
        assert_eq!(loaded.cameras.fallback, config.cameras.fallback);
        assert_eq!(loaded.cameras.dark_luma_threshold, 25);

        config.cameras.fallback.clear();
        config.save_to(path.to_str().unwrap()).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("fallback"), "{saved}");
        assert!(
            Config::load_from(path.to_str().unwrap())
                .unwrap()
                .cameras
                .fallback
                .is_empty()
        );
    }

    #[test]
    fn a_preset_level_still_checks_the_custom_value_being_set() {
        let config = Config::default();
        assert_eq!(config.security.level, "medium");
        assert!(config.with_key("security.rgb_threshold", "-0.1").is_err());
        assert!(config.with_key("security.ir_threshold", "1.5").is_err());
        assert!(config.with_key("security.detector", "bogus").is_err());
        assert!(config.with_key("security.hybrid_policy", "xor").is_err());
        let set = config.with_key("security.rgb_threshold", "0.45").unwrap();
        assert_eq!(set.security.rgb_threshold, 0.45);
        assert!(config.with_key("security.detector", "accurate").is_ok());
    }

    #[test]
    fn auth_delays_are_capped_when_set_and_when_read_from_the_file() {
        let config = Config::default();
        assert!(config.with_key("auth.start_delay_ms", "10000").is_ok());
        assert!(config.with_key("auth.start_delay_ms", "10001").is_err());
        assert!(
            config
                .with_key("auth.resume_grace_ms", "99999999999")
                .is_err()
        );

        let auth: AuthConfig = toml_edit::de::from_str(
            "start_delay_ms = 99999999\nresume_grace_ms = 99999999\nstart_delay_scope = \"all\"\n",
        )
        .unwrap();
        assert!(auth.validate().is_err());
        assert_eq!(
            auth.effective_start_delay_ms(false, AuthSurface::Elevation),
            MAX_AUTH_DELAY_MS
        );
        assert_eq!(
            auth.effective_start_delay_ms(true, AuthSurface::ScreenLock),
            MAX_AUTH_DELAY_MS
        );
    }

    #[test]
    fn a_file_over_the_delay_cap_loads_capped_and_still_takes_other_changes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        std::fs::write(
            &path,
            "[auth]\nstart_delay_ms = 20000\nresume_grace_ms = 99999\n",
        )
        .unwrap();
        let config = Config::load_from(path.to_str().unwrap()).unwrap();
        assert_eq!(config.auth.start_delay_ms, MAX_AUTH_DELAY_MS);
        assert_eq!(config.auth.resume_grace_ms, MAX_AUTH_DELAY_MS);
        assert!(config.with_key("liveness.enabled", "false").is_ok());
    }

    #[test]
    fn a_preset_level_reports_the_security_values_it_resolves_to() {
        let config = Config::default();
        assert_eq!(config.get_key("security.rgb_threshold").unwrap(), "0.4");
        assert_eq!(config.get_key("security.ir_threshold").unwrap(), "0.4");
        assert_eq!(config.get_key("security.detector").unwrap(), "standard");
        assert_eq!(
            config.get_key("security.hybrid_policy").unwrap(),
            "fallback_on_dark"
        );
        assert_eq!(
            config.get_stored_key("security.rgb_threshold").unwrap(),
            "0.0"
        );
        assert!(config.preset_overrides("security.rgb_threshold"));
        assert!(!config.preset_overrides("security.level"));

        let custom = config
            .with_key("security.level", "custom")
            .unwrap()
            .with_key("security.rgb_threshold", "0.45")
            .unwrap();
        assert_eq!(custom.get_key("security.rgb_threshold").unwrap(), "0.45");
        assert!(!custom.preset_overrides("security.rgb_threshold"));
        assert!(
            custom
                .resolved_view()
                .to_toml()
                .unwrap()
                .contains("rgb_threshold = 0.45")
        );
    }

    #[test]
    fn switching_to_custom_keeps_stored_values_and_fills_the_rest_from_the_preset() {
        let config = Config::default()
            .with_key("security.level", "high")
            .unwrap();
        let custom = config.with_key("security.level", "custom").unwrap();
        assert_eq!(custom.security.detector, "accurate");
        assert_eq!(custom.security.rgb_threshold, 0.5);
        assert_eq!(custom.security.hybrid_policy, "fallback_on_dark");

        let mut leftover = Config::default();
        leftover.security.rgb_threshold = 0.45;
        let custom = leftover.with_key("security.level", "custom").unwrap();
        assert_eq!(custom.security.rgb_threshold, 0.45);
        assert_eq!(custom.security.ir_threshold, 0.4);
    }

    #[test]
    fn config_keys_round_trip_through_get_and_set() {
        let config = Config::default();
        let enabled = config.liveness.enabled;
        assert_eq!(
            config.get_key("liveness.enabled").unwrap(),
            enabled.to_string()
        );
        let changed = config
            .with_key("liveness.enabled", &(!enabled).to_string())
            .unwrap();
        assert_eq!(changed.liveness.enabled, !enabled);
        let changed = config
            .with_key("cameras.dark_luma_threshold", "42")
            .unwrap();
        assert_eq!(changed.cameras.dark_luma_threshold, 42);
        assert!(
            config
                .with_key("cameras.dark_luma_threshold", "300")
                .is_err()
        );
        assert!(config.with_key("liveness.enabled", "maybe").is_err());
        assert!(config.with_key("liveness.nonsense", "1").is_err());
        assert!(config.with_key("liveness", "1").is_err());
        assert!(config.get_key("liveness").is_err());
        assert!(config.to_toml().unwrap().contains("[duress]"));
        assert!(config.with_key("liveness.ir_model", "true").is_err());
        assert!(config.with_key("liveness.ir_threshold", "0.6").is_err());
        assert!(config.with_key("auth.require_attention", "true").is_err());
        assert!(
            config
                .with_key("auth.prewarm_ir_on_resume", "true")
                .is_err()
        );
        assert!(config.with_key("cameras.auto_rotate", "false").is_err());
        assert!(
            config
                .with_key("cameras.allow_nonphysical_rgb", "true")
                .is_err()
        );
        assert!(
            config
                .with_key("cameras.allow_untrusted_rgb_writers", "true")
                .is_err()
        );
        for (key, value) in [
            ("duress.enabled", "true"),
            ("duress.closed_threshold", "0.8"),
            ("duress.hold_ms", "900"),
        ] {
            let err = config.with_key(key, value).unwrap_err().to_string();
            assert!(err.contains("restart gazed"), "{key}: {err}");
        }
    }
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn the_highest_allowed_threshold_can_still_be_matched() {
        let perfect_score = 1.0_f32;
        assert!(
            perfect_score > MAX_SECURITY_THRESHOLD as f32,
            "a threshold of {MAX_SECURITY_THRESHOLD} can never be matched, because scores are dot products of unit vectors and matching requires score > threshold"
        );
    }

    #[test]
    fn an_existing_config_below_the_minimum_seconds_falls_back_to_the_default() {
        for stale in [0.0, 0.05, 0.1, 0.19] {
            let liveness = LivenessConfig {
                max_seconds: stale,
                ..LivenessConfig::default()
            };
            assert!(liveness.validate().is_err(), "{stale} must be rejected");
            assert_eq!(
                liveness.effective_max_seconds(),
                DEFAULT_LIVENESS_MAX_SECONDS,
                "{stale} must fall back to the default rather than gate auth"
            );
        }
    }

    #[test]
    fn two_clients_changing_different_settings_both_survive() {
        let base = Config::default();
        let mut gui = base.clone();
        gui.auth.abort_if_lid_closed = !base.auth.abort_if_lid_closed;
        gui.cameras.rgb = CameraSources::Ordered(vec!["usb:1:2".into(), "primary".into()]);
        gui.cameras.set_ir_frame_size(Some((340, 340)));
        let cli = base.with_key("enrollment.max_templates", "7").unwrap();

        let after_cli = base
            .with_changes(&cli.changes_since(&base).unwrap())
            .unwrap();
        let both = after_cli
            .with_changes(&gui.changes_since(&base).unwrap())
            .unwrap();
        assert_eq!(both.enrollment.max_templates, 7);
        assert_eq!(both.auth.abort_if_lid_closed, gui.auth.abort_if_lid_closed);
        assert_eq!(both.cameras.rgb, gui.cameras.rgb);
        assert_eq!(both.cameras.ir_frame_size(), Some((340, 340)));

        let automatic = both
            .with_changes(&base.changes_since(&gui).unwrap())
            .unwrap();
        assert_eq!(automatic.cameras.ir_frame_size(), None);
        assert_eq!(automatic.enrollment.max_templates, 7);
        assert!(base.changes_since(&base).unwrap().is_empty());
    }

    #[test]
    fn a_partial_update_cannot_touch_file_only_or_unknown_settings() {
        let base = Config::default();
        let mut edited = base.clone();
        edited.duress.enabled = true;
        edited.auth.require_attention = !base.auth.require_attention;
        assert!(edited.changes_since(&base).unwrap().is_empty());
        for (key, value) in [
            ("duress.enabled", "true"),
            ("auth.require_attention", "true"),
            ("auth.typo", "true"),
            ("version", "2"),
            ("liveness.enabled", ""),
            ("liveness.enabled", "maybe"),
            ("liveness.enabled", "3"),
        ] {
            let change = [(key.to_string(), value.to_string())];
            assert!(base.with_changes(&change).is_err(), "{key} = {value:?}");
        }
    }

    #[test]
    fn only_a_longer_scan_than_the_default_extends_client_deadlines() {
        for (max_seconds, extra) in [(0.5, 0.0), (2.0, 0.0), (30.0, 28.0), (-1.0, 0.0)] {
            let liveness = LivenessConfig {
                max_seconds,
                ..LivenessConfig::default()
            };
            assert_eq!(liveness.time_beyond_default().as_secs_f64(), extra);
        }
    }

    #[test]
    fn effective_max_frames_scales_with_camera_fps() {
        let liveness = LivenessConfig {
            max_seconds: 2.0,
            ..LivenessConfig::default()
        };
        assert_eq!(liveness.effective_max_frames(30.0), 60);
        assert_eq!(liveness.effective_max_frames(60.0), 120);
        assert_eq!(liveness.effective_max_frames(15.0), 30);
        // Even a short duration still allows the minimum number of frames.
        let short_liveness = LivenessConfig {
            max_seconds: 0.2,
            ..LivenessConfig::default()
        };
        assert_eq!(
            short_liveness.effective_max_frames(10.0),
            MIN_LIVENESS_FRAMES
        );
    }

    #[test]
    fn the_smallest_allowed_frame_budget_can_reach_sustained_liveness() {
        const {
            assert!(
                MIN_LIVENESS_FRAMES > 5,
                "liveness needs 5 scored frames before its sustained path triggers"
            )
        };
    }

    #[test]
    fn validate_rejects_unknown_parallel_capture_mode() {
        let bad = CameraConfig {
            parallel_capture: "sometimes".to_string(),
            ..CameraConfig::default()
        };
        assert!(bad.validate().is_err());
        assert_eq!(bad.parallel_capture(), "never");

        for mode in PARALLEL_CAPTURE_OPTIONS {
            let cameras = CameraConfig {
                parallel_capture: mode.to_string(),
                ..CameraConfig::default()
            };
            cameras.validate().unwrap();
            assert_eq!(cameras.parallel_capture(), mode);
        }
    }

    #[test]
    fn untrusted_rgb_writers_requires_the_nonphysical_opt_in() {
        let mut cameras = CameraConfig {
            allow_untrusted_rgb_writers: true,
            ..CameraConfig::default()
        };
        assert!(cameras.validate().is_err());
        assert!(!cameras.nonphysical_rgb_opt_in().allow_untrusted_writers);

        cameras.allow_nonphysical_rgb = true;
        cameras.validate().unwrap();
        assert_eq!(
            cameras.nonphysical_rgb_opt_in(),
            NonphysicalRgbOptIn {
                enabled: true,
                allow_untrusted_writers: true,
            }
        );
    }

    #[test]
    fn parallel_capture_indices_round_trip() {
        for (index, mode) in PARALLEL_CAPTURE_OPTIONS.iter().enumerate() {
            let cameras = CameraConfig {
                parallel_capture: (*mode).to_string(),
                ..CameraConfig::default()
            };
            assert_eq!(cameras.parallel_capture_index(), index as u32);
            assert_eq!(
                CameraConfig::parallel_capture_from_index(index),
                (*mode).to_string()
            );
        }
        assert_eq!(
            CameraConfig::parallel_capture_from_index(PARALLEL_CAPTURE_OPTIONS.len()),
            "never".to_string()
        );
    }

    #[test]
    fn liveness_validate_rejects_degenerate_settings() {
        let mut cfg = LivenessConfig::default();
        cfg.validate().unwrap();

        for bad in [-1.0, 0.0, 0.09, 1.01, f64::NAN, f64::INFINITY] {
            cfg.threshold = bad;
            assert!(cfg.validate().is_err(), "{bad}");
            assert_eq!(cfg.effective_threshold(), default_liveness_threshold());
        }

        cfg.threshold = 0.9;
        assert_eq!(cfg.effective_threshold(), 0.9);

        cfg.max_seconds = 0.0;
        assert!(cfg.validate().is_err());
        assert_eq!(cfg.effective_max_seconds(), DEFAULT_LIVENESS_MAX_SECONDS);

        cfg.max_seconds = 2.5;
        cfg.validate().unwrap();
        assert_eq!(cfg.effective_max_seconds(), 2.5);

        for bad in [0.0, 1.01, f64::NAN] {
            cfg.ir_threshold = bad;
            assert!(cfg.validate().is_err(), "{bad}");
            assert_eq!(cfg.effective_ir_threshold(), DEFAULT_IR_LIVENESS_THRESHOLD);
        }
        cfg.ir_threshold = 0.7;
        cfg.validate().unwrap();
        assert_eq!(cfg.effective_ir_threshold(), 0.7);
    }

    #[test]
    fn ir_model_is_opt_in_and_needs_liveness() {
        let mut cfg = LivenessConfig::default();
        assert!(!cfg.ir_model);
        assert!(!cfg.ir_model_enabled());
        cfg.ir_model = true;
        assert!(cfg.ir_model_enabled());
        cfg.enabled = false;
        assert!(!cfg.ir_model_enabled());

        let config: Config = toml_edit::de::from_str("[liveness]\nenabled = true\n").unwrap();
        assert!(!config.liveness.ir_model);
        assert_eq!(config.liveness.ir_threshold, DEFAULT_IR_LIVENESS_THRESHOLD);
        assert!(
            unknown_config_keys("[liveness]\nir_model = true\nir_threshold = 0.6\n").is_empty()
        );
    }

    #[test]
    fn load_from_falls_back_on_a_degenerate_custom_threshold() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        std::fs::write(
            &path,
            "[security]\nlevel = \"custom\"\nthreshold = 0.0\n\n[liveness]\nthreshold = 0.0\nmax_seconds = 0.0\n",
        )
        .unwrap();

        let config = Config::load_from(path.to_str().unwrap()).unwrap();
        assert_eq!(
            config.security.threshold(),
            DEFAULT_SECURITY_THRESHOLD as f32
        );
        assert_eq!(
            config.security.ir_threshold(),
            DEFAULT_SECURITY_THRESHOLD as f32
        );
        assert_eq!(
            config.liveness.effective_threshold(),
            default_liveness_threshold()
        );
        assert_eq!(
            config.liveness.effective_max_seconds(),
            DEFAULT_LIVENESS_MAX_SECONDS
        );
    }

    #[test]
    fn load_from_migrates_legacy_max_frames() {
        // Case 1: default 40 frames migrates to 2.0s.
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        let legacy = "[liveness]\nenabled = true\nthreshold = 0.85\nmax_frames = 40\n";
        std::fs::write(&path, legacy).unwrap();

        let config = Config::load_from(path.to_str().unwrap()).unwrap();
        assert_eq!(config.liveness.max_seconds, 2.0);
        assert_eq!(config.liveness.threshold, 0.85);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), legacy);

        Config::migrate_file(path.to_str().unwrap());
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("max_seconds = 2.0"));
        assert!(!on_disk.contains("max_frames"));

        // Case 2: custom non-40 frames migrates faithfully (e.g. 25 frames -> 0.83s).
        let temp2 = tempfile::tempdir().unwrap();
        let path2 = temp2.path().join("config.toml");
        std::fs::write(
            &path2,
            "[liveness]\nenabled = true\nthreshold = 0.8\nmax_frames = 25\n",
        )
        .unwrap();

        let config2 = Config::load_from(path2.to_str().unwrap()).unwrap();
        assert_eq!(config2.liveness.max_seconds, 0.83);

        Config::migrate_file(path2.to_str().unwrap());
        let on_disk2 = std::fs::read_to_string(&path2).unwrap();
        assert!(on_disk2.contains("max_seconds = 0.83"));
        assert!(!on_disk2.contains("max_frames"));
    }

    #[test]
    fn an_unversioned_never_becomes_auto_once() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        let path = path.to_str().unwrap();
        std::fs::write(
            path,
            "[cameras]\nrgb = \"primary\"\nparallel_capture = \"never\"\n",
        )
        .unwrap();

        assert_eq!(
            Config::load_from(path).unwrap().cameras.parallel_capture(),
            "auto"
        );
        Config::migrate_file(path);
        let on_disk = std::fs::read_to_string(path).unwrap();
        assert!(on_disk.starts_with("version = 1\n"), "{on_disk}");
        assert!(on_disk.contains("parallel_capture = \"auto\""), "{on_disk}");

        let mut config = Config::load_from(path).unwrap();
        config.cameras.parallel_capture = "never".to_string();
        config.save_to(path).unwrap();
        Config::migrate_file(path);
        let kept = Config::load_from(path).unwrap();
        assert_eq!(kept.version, CONFIG_VERSION);
        assert_eq!(kept.cameras.parallel_capture(), "never");
    }

    #[test]
    fn a_config_needing_no_migration_is_left_alone() {
        for contents in [
            "[cameras]\nparallel_capture = \"always\"\n",
            "[security]\nlevel = \"high\"\n",
            "version = 1\n\n[cameras]\nparallel_capture = \"never\"\n",
        ] {
            assert_eq!(migrate_legacy_config_contents(contents), None, "{contents}");
        }
        let config: Config = toml_edit::de::from_str("[security]\nlevel = \"high\"\n").unwrap();
        assert_eq!(config.version, CONFIG_VERSION);
    }

    #[test]
    fn a_saved_config_records_its_version() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        let path = path.to_str().unwrap();
        std::fs::write(path, "# admin notes\n[security]\nlevel = \"high\"\n").unwrap();
        Config::load_from(path).unwrap().save_to(path).unwrap();
        let on_disk = std::fs::read_to_string(path).unwrap();
        assert!(on_disk.contains("# admin notes"), "{on_disk}");
        assert_eq!(
            on_disk.parse::<toml_edit::DocumentMut>().unwrap()["version"].as_integer(),
            Some(1)
        );
    }

    #[test]
    fn inference_config_accepts_supported_provider_device_pairs() {
        let supported = [
            ("cpu", "cpu"),
            ("openvino", "cpu"),
            ("openvino", "gpu"),
            ("openvino", "npu"),
            ("auto", "npu"),
            ("vitis", "npu"),
        ];

        for (execution_provider, device) in supported {
            let inference = InferenceConfig {
                execution_provider: execution_provider.to_string(),
                device: device.to_string(),
            };
            inference.validate().unwrap();
        }
    }

    #[test]
    fn inference_config_rejects_invalid_pairs() {
        let invalid = [
            ("cpu", "gpu"),
            ("cpu", "npu"),
            ("openvino", "cuda"),
            ("webgpu", "gpu"),
            ("auto", "cpu"),
            ("auto", "gpu"),
            ("vitis", "cpu"),
            ("vitis", "gpu"),
        ];

        for (execution_provider, device) in invalid {
            let inference = InferenceConfig {
                execution_provider: execution_provider.to_string(),
                device: device.to_string(),
            };
            assert!(inference.validate().is_err());
        }
    }

    #[test]
    fn a_value_this_build_cannot_show_is_not_representable() {
        let unknown = InferenceConfig {
            execution_provider: "webgpu".to_string(),
            device: "cuda".to_string(),
        };
        assert!(!unknown.is_representable());
        assert!(InferenceConfig::default().is_representable());

        let openvino = InferenceConfig {
            execution_provider: "openvino".to_string(),
            device: "npu".to_string(),
        };
        assert!(openvino.is_representable());
    }

    #[test]
    fn load_from_tolerates_invalid_level_with_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        std::fs::write(&path, "[security]\nlevel = \"bogus\"\n").unwrap();

        let config = Config::load_from(path.to_str().unwrap()).unwrap();
        assert_eq!(config.security.detector(), "det_500m.onnx");
    }

    #[test]
    fn misspelled_keys_are_reported_as_unknown() {
        let contents =
            "[storage]\nencrypt_template = true\n\n[auth]\nrequire_confirmation_elavation = true\n";
        let unknown = unknown_config_keys(contents);
        assert_eq!(
            unknown,
            vec![
                "auth.require_confirmation_elavation".to_string(),
                "storage.encrypt_template".to_string(),
            ]
        );
    }

    #[test]
    fn correctly_spelled_and_legacy_keys_are_not_reported() {
        let contents = "[storage]\nencrypt_templates = true\n\n[auth]\nrequire_confirmation = true\nrequire_confirmation_elevation = true\n\n[security]\nthreshold = 0.5\n";
        assert!(unknown_config_keys(contents).is_empty());
    }

    #[test]
    fn unknown_keys_inside_fallback_cameras_are_reported() {
        let contents = format!("{SURFACE_CAMERAS}emiter_enabled = true\n");
        assert_eq!(
            unknown_config_keys(&contents),
            vec!["cameras.fallback[0].emiter_enabled".to_string()]
        );
    }

    #[test]
    fn every_camera_system_field_is_a_known_fallback_key() {
        let system = CameraSystem {
            rgb: "primary".into(),
            ir: "/dev/video2".to_string(),
            ir_frame_width: Some(340),
            ir_frame_height: Some(340),
            emitter_enabled: true,
            ir_source_marker: Some("marker".to_string()),
            ir_source_driver: Some("driver".to_string()),
        };
        let doc = toml_edit::ser::to_document(&system).unwrap();
        let mut keys: Vec<&str> = doc.as_table().iter().map(|(key, _)| key).collect();
        let mut known = CAMERA_SYSTEM_KEYS.to_vec();
        keys.sort();
        known.sort();
        assert_eq!(keys, known);
    }

    #[test]
    fn an_unknown_table_is_reported() {
        assert_eq!(
            unknown_config_keys("[storrage]\nencrypt_templates = true\n"),
            vec!["storrage".to_string()]
        );
    }

    #[test]
    fn the_packaged_config_has_no_unknown_keys() {
        let contents = include_str!("../../../../packaging/config/config.toml");
        assert!(unknown_config_keys(contents).is_empty());
    }

    #[test]
    fn the_dbus_signature_is_unchanged() {
        use zbus::Type;
        assert_eq!(
            crate::dbus::DbusConfig::SIGNATURE.to_string(),
            "((ss)(sssdds)(ssbys)(bbbbbtts)(ud)(bdd)(b))"
        );
    }

    #[test]
    fn legacy_require_confirmation_applies_to_both_surfaces() {
        let auth: AuthConfig = toml_edit::de::from_str("require_confirmation = true\n").unwrap();
        assert!(auth.require_confirmation_lock_screen);
        assert!(auth.require_confirmation_elevation);
        assert!(auth.requires_confirmation(AuthSurface::Elevation));
        assert!(auth.requires_confirmation(AuthSurface::ScreenLock));
    }

    #[test]
    fn an_explicit_split_key_overrides_the_legacy_key() {
        let auth: AuthConfig = toml_edit::de::from_str(
            "require_confirmation = true\nrequire_confirmation_elevation = false\n",
        )
        .unwrap();
        assert!(auth.require_confirmation_lock_screen);
        assert!(!auth.require_confirmation_elevation);
    }

    #[test]
    fn only_elevation_confirmation_defaults_on_without_any_key() {
        let auth: AuthConfig = toml_edit::de::from_str("").unwrap();
        assert!(!auth.require_confirmation_lock_screen);
        assert!(auth.require_confirmation_elevation);
    }

    #[test]
    fn ssh_trusted_hosts_match_exactly_or_by_wildcard() {
        let auth: AuthConfig = toml_edit::de::from_str("").unwrap();
        assert!(!auth.trusts_ssh_host("192.0.2.10"));
        let auth: AuthConfig =
            toml_edit::de::from_str("ssh_trusted_hosts = [\"192.0.2.10\"]\n").unwrap();
        assert!(auth.trusts_ssh_host("192.0.2.10"));
        assert!(!auth.trusts_ssh_host("192.0.2.100"));
        let auth: AuthConfig = toml_edit::de::from_str("ssh_trusted_hosts = [\"*\"]\n").unwrap();
        assert!(auth.trusts_ssh_host("198.51.100.7"));
        let auth: AuthConfig = toml_edit::de::from_str("ssh_trusted_hosts = [\"\"]\n").unwrap();
        assert!(!auth.trusts_ssh_host(""));
    }

    #[test]
    fn a_legacy_false_still_turns_elevation_confirmation_off() {
        let auth: AuthConfig = toml_edit::de::from_str("require_confirmation = false\n").unwrap();
        assert!(!auth.require_confirmation_lock_screen);
        assert!(!auth.require_confirmation_elevation);
    }

    #[test]
    fn load_from_keeps_loading_when_a_key_is_misspelled() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        std::fs::write(
            &path,
            "[storage]\nencrypt_template = true\n\n[security]\nlevel = \"high\"\n",
        )
        .unwrap();

        let config = Config::load_from(path.to_str().unwrap()).unwrap();
        assert!(config.storage.encrypt_templates);
        assert_eq!(config.security.level, "high");
        assert_eq!(
            unknown_config_keys(&std::fs::read_to_string(&path).unwrap()),
            vec!["storage.encrypt_template".to_string()]
        );
    }

    #[test]
    fn load_from_honours_the_legacy_confirmation_key() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        std::fs::write(&path, "[auth]\nrequire_confirmation = true\n").unwrap();

        let config = Config::load_from(path.to_str().unwrap()).unwrap();
        assert!(config.auth.require_confirmation_lock_screen);
        assert!(config.auth.require_confirmation_elevation);
        assert!(unknown_config_keys(&std::fs::read_to_string(&path).unwrap()).is_empty());
    }

    #[test]
    fn save_to_keeps_comments_and_file_mode() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        let original = include_str!("../../../../packaging/config/config.toml");
        fs::write(&path, original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        let comments_before = original
            .lines()
            .filter(|l| l.trim_start().starts_with('#'))
            .count();
        assert!(comments_before > 20, "fixture should be comment-heavy");

        let mut config = Config::load_from(path.to_str().unwrap()).unwrap();
        config.security.level = "high".to_string();
        config.save_to(path.to_str().unwrap()).unwrap();

        let rewritten = fs::read_to_string(&path).unwrap();
        let comments_after = rewritten
            .lines()
            .filter(|l| l.trim_start().starts_with('#'))
            .count();
        assert_eq!(
            comments_after, comments_before,
            "every comment must survive a save"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644,
            "an existing file's mode must not change"
        );
        assert_eq!(
            Config::load_from(path.to_str().unwrap())
                .unwrap()
                .security
                .level,
            "high",
            "the edited value must actually be written"
        );
    }

    #[test]
    fn save_to_a_new_file_uses_the_packaged_mode() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        Config::default().save_to(path.to_str().unwrap()).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }

    #[test]
    fn save_to_preserves_a_tightened_mode() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        fs::write(&path, "[security]\nlevel = \"medium\"\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        Config::default().save_to(path.to_str().unwrap()).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600,
            "a deliberately tightened mode must be kept"
        );
    }

    fn config_temp_files(dir: &Path, file_name: &str) -> Vec<PathBuf> {
        let prefix = format!(".{file_name}.");
        fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.starts_with(&prefix) && name.ends_with(".tmp"))
                    .unwrap_or(false)
            })
            .collect()
    }

    #[test]
    fn save_to_cleans_up_after_replace_failure_and_allows_retry() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        fs::create_dir(&path).unwrap();

        let err = Config::default()
            .save_to(path.to_str().unwrap())
            .unwrap_err();
        assert!(
            err.to_string().contains("failed to replace config file"),
            "unexpected error: {err:#}"
        );
        assert!(
            config_temp_files(temp.path(), "config.toml").is_empty(),
            "failed save must not leave a process-specific temp file"
        );

        fs::remove_dir(&path).unwrap();
        Config::default().save_to(path.to_str().unwrap()).unwrap();
        assert!(Config::load_from(path.to_str().unwrap()).is_ok());
    }

    #[test]
    fn atomic_replace_cleans_up_after_rename_failure_and_allows_retry() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        fs::create_dir(&path).unwrap();

        replace_file_atomically(&path, "[security]\nlevel = \"high\"\n").unwrap_err();
        assert!(
            config_temp_files(temp.path(), "config.toml").is_empty(),
            "failed atomic replace must not leave a process-specific temp file"
        );

        fs::remove_dir(&path).unwrap();
        replace_file_atomically(&path, "[security]\nlevel = \"high\"\n").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[security]\nlevel = \"high\"\n"
        );
    }

    #[test]
    fn load_from_missing_file_returns_default() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("missing.toml");

        let config = Config::load_from(path.to_str().unwrap()).unwrap();
        assert_eq!(
            config.security.detector(),
            SecurityLevel::medium().detector()
        );
        assert_eq!(config.inference.execution_provider, "cpu");
        assert_eq!(config.inference.device, "cpu");
        assert_eq!(config.cameras.rgb, DEFAULT_RGB_CAMERA.into());
        assert_eq!(config.cameras.dark_luma_threshold, 20);
        assert_eq!(config.cameras.parallel_capture(), "auto");
        assert!(config.cameras.auto_rotate);
        assert!(config.auth.abort_if_ssh);
        assert!(config.auth.abort_if_lid_closed);
        assert!(!config.auth.abort_before_first_resume);
        assert_eq!(config.enrollment.max_templates, 2);
        assert_eq!(
            config.enrollment.min_face_size_ratio,
            DEFAULT_ENROLLMENT_MIN_FACE_SIZE_RATIO
        );
        assert!(config.storage.encrypt_templates);
    }

    #[test]
    fn save_to_and_load_from_round_trip() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        let config = Config {
            version: CONFIG_VERSION,
            inference: InferenceConfig {
                execution_provider: "openvino".to_string(),
                device: "gpu".to_string(),
            },
            security: SecurityLevel::high(),
            cameras: CameraConfig {
                rgb: "primary".into(),
                allow_nonphysical_rgb: true,
                allow_untrusted_rgb_writers: true,
                ir: "pipewiresrc target-object=some-ir-camera".to_string(),
                emitter_enabled: true,
                dark_luma_threshold: 55,
                parallel_capture: "auto".to_string(),
                auto_rotate: false,
                ir_frame_width: Some(340),
                ir_frame_height: Some(340),
                ir_source_marker: Some("/run/surface_ir_bridge_dev".to_string()),
                ir_source_driver: None,
                fallback: vec![CameraSystem {
                    rgb: "usb:045e:0991".into(),
                    ir: "/dev/video6".to_string(),
                    ir_frame_width: None,
                    ir_frame_height: None,
                    emitter_enabled: true,
                    ir_source_marker: None,
                    ir_source_driver: None,
                }],
            },
            auth: AuthConfig {
                abort_if_ssh: true,
                ssh_trusted_hosts: vec!["192.0.2.10".to_string()],
                abort_if_lid_closed: false,
                abort_before_first_resume: true,
                require_confirmation_lock_screen: true,
                require_confirmation_elevation: true,
                require_attention: false,
                prewarm_ir_on_resume: true,
                resume_grace_ms: 3000,
                start_delay_ms: 1500,
                start_delay_scope: "screen_lock".to_string(),
            },
            enrollment: EnrollmentConfig {
                max_templates: 8,
                min_face_size_ratio: 0.20,
            },
            liveness: LivenessConfig {
                enabled: true,
                threshold: 0.9,
                max_seconds: 2.5,
                ir_model: true,
                ir_threshold: 0.6,
            },
            storage: StorageConfig {
                encrypt_templates: true,
                unlock_gnome_keyring: true,
                unlock_kwallet: true,
            },
            duress: DuressConfig {
                enabled: true,
                closed_threshold: 0.8,
                hold_ms: 900,
            },
        };

        config.save_to(path.to_str().unwrap()).unwrap();
        let loaded = Config::load_from(path.to_str().unwrap()).unwrap();

        assert_eq!(loaded.security.detector(), SecurityLevel::high().detector());
        assert_eq!(loaded.inference.execution_provider, "openvino");
        assert_eq!(loaded.inference.device, "gpu");
        assert_eq!(
            loaded.security.recognizer(),
            SecurityLevel::high().recognizer()
        );
        assert_eq!(loaded.cameras.rgb, "primary".into());
        assert!(loaded.cameras.allow_nonphysical_rgb);
        assert!(loaded.cameras.allow_untrusted_rgb_writers);
        assert_eq!(
            loaded.cameras.ir,
            "pipewiresrc target-object=some-ir-camera"
        );
        assert!(loaded.cameras.emitter_enabled);
        assert_eq!(loaded.cameras.dark_luma_threshold, 55);
        assert_eq!(loaded.cameras.parallel_capture(), "auto");
        assert_eq!(loaded.cameras.ir_frame_size(), Some((340, 340)));
        assert!(!loaded.cameras.auto_rotate);
        assert_eq!(loaded.cameras.fallback, config.cameras.fallback);
        assert!(loaded.auth.abort_if_ssh);
        assert_eq!(loaded.auth.ssh_trusted_hosts, ["192.0.2.10"]);
        assert!(!loaded.auth.abort_if_lid_closed);
        assert!(loaded.auth.abort_before_first_resume);
        assert!(loaded.auth.require_confirmation_lock_screen);
        assert!(loaded.auth.require_confirmation_elevation);
        assert_eq!(loaded.auth.resume_grace_ms, 3000);
        assert_eq!(loaded.auth.start_delay_ms, 1500);
        assert_eq!(loaded.auth.start_delay_scope(), "screen_lock");
        assert_eq!(loaded.enrollment.max_templates, 8);
        assert_eq!(loaded.enrollment.min_face_size_ratio, 0.20);
        assert!(loaded.liveness.enabled);
        assert_eq!(loaded.liveness.threshold, 0.9);
        assert_eq!(loaded.liveness.max_seconds, 2.5);
        assert!(loaded.liveness.ir_model);
        assert_eq!(loaded.liveness.ir_threshold, 0.6);
        assert!(loaded.storage.encrypt_templates);
        assert!(loaded.storage.unlock_gnome_keyring);
        assert!(loaded.storage.unlock_kwallet);
        assert!(loaded.duress.enabled);
        assert_eq!(loaded.duress.closed_threshold, 0.8);
        assert_eq!(loaded.duress.hold_ms, 900);
    }

    #[test]
    fn duress_is_off_by_default_and_falls_back_on_invalid_values() {
        let duress = Config::default().duress;
        assert!(!duress.enabled);
        assert!(duress.validate().is_ok());
        assert_eq!(
            duress.effective_closed_threshold(),
            DEFAULT_DURESS_CLOSED_THRESHOLD as f32
        );

        for closed_threshold in [0.1, 1.5, f64::NAN] {
            let bad = DuressConfig {
                closed_threshold,
                ..DuressConfig::default()
            };
            assert!(bad.validate().is_err());
            assert_eq!(
                bad.effective_closed_threshold(),
                DEFAULT_DURESS_CLOSED_THRESHOLD as f32
            );
        }

        let long_hold = DuressConfig {
            hold_ms: MAX_DURESS_HOLD_MS + 1,
            ..DuressConfig::default()
        };
        assert!(long_hold.validate().is_err());
        assert_eq!(
            long_hold.effective_hold(),
            std::time::Duration::from_millis(MAX_DURESS_HOLD_MS)
        );
    }

    #[test]
    fn duress_hold_frames_cover_the_hold_at_camera_fps() {
        let duress = DuressConfig {
            hold_ms: 600,
            ..DuressConfig::default()
        };
        assert_eq!(duress.effective_hold_frames(30.0), 19);
        assert_eq!(duress.effective_hold_frames(f64::NAN), 19);

        let long_hold = DuressConfig {
            hold_ms: MAX_DURESS_HOLD_MS,
            ..DuressConfig::default()
        };
        assert_eq!(long_hold.effective_hold_frames(30.0), 151);
    }

    #[test]
    fn ir_camera_fields_default_empty_and_disabled() {
        let config: Config = toml_edit::de::from_str(
            r#"
            [cameras]
            rgb = "primary"
            "#,
        )
        .unwrap();

        assert_eq!(config.cameras.ir, "");
        assert!(!config.cameras.emitter_enabled);
    }

    #[test]
    fn partial_toml_uses_liveness_serde_defaults() {
        let config: Config = toml_edit::de::from_str(
            r#"
            [liveness]
            enabled = true
            "#,
        )
        .unwrap();

        assert!(config.liveness.enabled);
        assert!((config.liveness.threshold - 0.8).abs() < f64::EPSILON);
        assert_eq!(config.liveness.max_seconds, DEFAULT_LIVENESS_MAX_SECONDS);
    }

    #[test]
    fn partial_toml_uses_serde_defaults() {
        let config: Config = toml_edit::de::from_str(
            r#"
            [security]
            level = "maximum"
            "#,
        )
        .unwrap();

        assert_eq!(
            config.security.detector(),
            SecurityLevel::maximum().detector()
        );
        assert_eq!(config.cameras.rgb, DEFAULT_RGB_CAMERA.into());
        assert_eq!(config.cameras.dark_luma_threshold, 20);
        assert_eq!(config.cameras.parallel_capture(), "auto");
        assert!(config.auth.abort_if_ssh);
        assert!(config.auth.abort_if_lid_closed);
        assert!(!config.auth.abort_before_first_resume);
        assert!(!config.auth.require_confirmation_lock_screen);
        assert!(config.auth.require_confirmation_elevation);
        assert!(!config.auth.require_attention);
        assert!(!config.auth.prewarm_ir_on_resume);
        assert!(!config.auth.prewarms_ir_on_resume());
        assert_eq!(config.auth.start_delay_ms, 0);
        assert_eq!(config.enrollment.max_templates, 2);
        assert_eq!(
            config.enrollment.min_face_size_ratio,
            DEFAULT_ENROLLMENT_MIN_FACE_SIZE_RATIO
        );
        assert!(config.storage.encrypt_templates);
    }

    #[test]
    fn config_round_trips_through_the_dbus_value_used_by_the_config_property() {
        let mut cfg = Config::default();
        cfg.auth.start_delay_ms = 4500;
        cfg.auth.resume_grace_ms = 1500;
        cfg.security = SecurityLevel::custom_with_thresholds(
            "standard".to_string(),
            "standard".to_string(),
            0.61,
            0.29,
            String::new(),
        );

        let value = zbus::OwnedVariant::try_from(crate::dbus::DbusConfig::from(cfg)).unwrap();
        let back = crate::dbus::DbusConfig::try_from(value)
            .map(Config::from)
            .unwrap();

        assert_eq!(back.auth.start_delay_ms, 4500);
        assert_eq!(back.auth.resume_grace_ms, 1500);
        assert!((back.security.rgb_threshold() - 0.61).abs() < f32::EPSILON);
        assert!((back.security.ir_threshold() - 0.29).abs() < f32::EPSILON);
    }

    #[test]
    fn start_delay_outside_a_lock_does_not_stack_with_resume_grace() {
        let mut auth = AuthConfig::default();
        let lock = AuthSurface::ScreenLock;

        assert_eq!(auth.effective_start_delay_ms(false, lock), 0);
        assert_eq!(auth.effective_start_delay_ms(true, lock), 0);

        auth.start_delay_ms = 5000;
        assert_eq!(auth.effective_start_delay_ms(false, lock), 5000);
        assert_eq!(auth.effective_start_delay_ms(true, lock), 5000);

        auth.resume_grace_ms = 3000;
        assert_eq!(auth.effective_start_delay_ms(false, lock), 5000);
        assert_eq!(auth.effective_start_delay_ms(true, lock), 5000);

        auth.resume_grace_ms = 8000;
        assert_eq!(auth.effective_start_delay_ms(false, lock), 5000);
        assert_eq!(auth.effective_start_delay_ms(true, lock), 8000);

        auth.start_delay_ms = 0;
        assert_eq!(auth.effective_start_delay_ms(false, lock), 0);
        assert_eq!(auth.effective_start_delay_ms(true, lock), 8000);
    }

    #[test]
    fn default_scope_spares_elevation_and_login() {
        let auth = AuthConfig {
            start_delay_ms: 3000,
            ..Default::default()
        };

        assert_eq!(auth.start_delay_scope(), "screen_lock");
        assert_eq!(
            auth.effective_start_delay_ms(false, AuthSurface::ScreenLock),
            3000
        );
        for surface in [AuthSurface::Elevation, AuthSurface::Login] {
            assert_eq!(auth.effective_start_delay_ms(false, surface), 0);
        }
    }

    #[test]
    fn start_delay_is_measured_from_the_lock_not_each_auth() {
        let auth = AuthConfig {
            start_delay_ms: 3000,
            ..Default::default()
        };
        let lock = AuthSurface::ScreenLock;

        assert_eq!(auth.start_delay_after_lock_ms(false, lock, None), 3000);
        assert_eq!(auth.start_delay_after_lock_ms(false, lock, Some(0)), 3000);
        assert_eq!(
            auth.start_delay_after_lock_ms(false, lock, Some(1000)),
            2000
        );
        assert_eq!(auth.start_delay_after_lock_ms(false, lock, Some(3000)), 0);
        assert_eq!(auth.start_delay_after_lock_ms(false, lock, Some(60_000)), 0);
    }

    #[test]
    fn resume_grace_survives_an_already_elapsed_lock_window() {
        let auth = AuthConfig {
            start_delay_ms: 3000,
            resume_grace_ms: 2000,
            ..Default::default()
        };
        let lock = AuthSurface::ScreenLock;

        assert_eq!(auth.start_delay_after_lock_ms(false, lock, Some(60_000)), 0);
        assert_eq!(
            auth.start_delay_after_lock_ms(true, lock, Some(60_000)),
            2000
        );
    }

    #[test]
    fn elapsed_lock_time_never_revives_a_scoped_out_surface() {
        let auth = AuthConfig {
            start_delay_ms: 3000,
            ..Default::default()
        };

        for surface in [AuthSurface::Elevation, AuthSurface::Login] {
            assert_eq!(auth.start_delay_after_lock_ms(false, surface, None), 0);
            assert_eq!(auth.start_delay_after_lock_ms(false, surface, Some(0)), 0);
        }
    }

    #[test]
    fn screen_lock_scope_exempts_elevation_and_login() {
        let auth = AuthConfig {
            start_delay_ms: 3000,
            start_delay_scope: "screen_lock".to_string(),
            ..Default::default()
        };

        assert_eq!(
            auth.effective_start_delay_ms(false, AuthSurface::ScreenLock),
            3000
        );
        assert_eq!(
            auth.effective_start_delay_ms(false, AuthSurface::Elevation),
            0
        );
        assert_eq!(auth.effective_start_delay_ms(false, AuthSurface::Login), 0);
    }

    #[test]
    fn resume_grace_is_not_scoped_away_by_screen_lock() {
        let auth = AuthConfig {
            start_delay_ms: 3000,
            resume_grace_ms: 5000,
            start_delay_scope: "screen_lock".to_string(),
            ..Default::default()
        };

        assert_eq!(
            auth.effective_start_delay_ms(true, AuthSurface::Elevation),
            5000
        );
        assert_eq!(
            auth.effective_start_delay_ms(false, AuthSurface::Elevation),
            0
        );
    }

    #[test]
    fn invalid_scope_falls_back_to_delaying_everything() {
        let auth = AuthConfig {
            start_delay_ms: 3000,
            start_delay_scope: "lockscreen".to_string(),
            ..Default::default()
        };

        assert_eq!(auth.start_delay_scope(), "all");
        assert_eq!(
            auth.effective_start_delay_ms(false, AuthSurface::Elevation),
            3000
        );
    }

    #[test]
    fn lock_screen_and_elevation_confirmation_toggles_are_independent() {
        let lock_only = AuthConfig {
            require_confirmation_lock_screen: true,
            require_confirmation_elevation: false,
            ..Default::default()
        };
        assert!(lock_only.requires_confirmation(AuthSurface::ScreenLock));
        assert!(lock_only.requires_confirmation(AuthSurface::Login));
        assert!(!lock_only.requires_confirmation(AuthSurface::Elevation));
        assert!(!lock_only.requires_confirmation(AuthSurface::Direct));

        let elevation_only = AuthConfig {
            require_confirmation_lock_screen: false,
            require_confirmation_elevation: true,
            ..Default::default()
        };
        assert!(!elevation_only.requires_confirmation(AuthSurface::ScreenLock));
        assert!(!elevation_only.requires_confirmation(AuthSurface::Login));
        assert!(elevation_only.requires_confirmation(AuthSurface::Elevation));
        assert!(!elevation_only.requires_confirmation(AuthSurface::Direct));
    }

    #[test]
    fn elevation_and_login_services_are_classified() {
        for service in ["sudo", "sudo-i", "su", "su-l", "doas", "polkit-1", "pkexec"] {
            assert_eq!(
                classify_pam_service(Some(service)),
                AuthSurface::Elevation,
                "{service}"
            );
        }
        for service in ["login", "sddm", "lightdm", "greetd", "gdm-password"] {
            assert_eq!(
                classify_pam_service(Some(service)),
                AuthSurface::Login,
                "{service}"
            );
        }
    }

    #[test]
    fn unknown_and_ambiguous_services_are_treated_as_screen_locks() {
        for service in [
            "hyprlock-gaze",
            "hyprlock-gaze-simultaneous",
            "gaze",
            "swaylock",
            "some-locker-nobody-has-heard-of",
            "gdm-face",
        ] {
            assert_eq!(
                classify_pam_service(Some(service)),
                AuthSurface::ScreenLock,
                "{service}"
            );
        }
    }

    #[test]
    fn callers_with_no_pam_service_are_direct() {
        assert_eq!(classify_pam_service(None), AuthSurface::Direct);
        assert_eq!(classify_pam_service(Some("")), AuthSurface::Direct);
    }

    #[test]
    fn a_resume_grace_keeps_the_camera_off_at_wake() {
        let auth = AuthConfig {
            prewarm_ir_on_resume: true,
            ..Default::default()
        };
        assert!(auth.prewarms_ir_on_resume());

        let held = AuthConfig {
            resume_grace_ms: 3000,
            ..auth
        };
        assert!(!held.prewarms_ir_on_resume());
    }

    #[test]
    fn direct_callers_never_wait_out_the_start_delay() {
        for scope in ["screen_lock", "all"] {
            let auth = AuthConfig {
                start_delay_ms: 3000,
                resume_grace_ms: 5000,
                start_delay_scope: scope.to_string(),
                ..Default::default()
            };

            assert_eq!(
                auth.effective_start_delay_ms(false, AuthSurface::Direct),
                0,
                "{scope}"
            );
            assert_eq!(
                auth.effective_start_delay_ms(true, AuthSurface::Direct),
                5000,
                "{scope}"
            );
            assert_eq!(
                auth.effective_start_delay_ms(false, AuthSurface::ScreenLock),
                3000,
                "{scope}"
            );
        }
    }

    #[test]
    fn enrollment_face_size_ratio_validates_and_falls_back_safely() {
        let mut enrollment = EnrollmentConfig::default();
        assert!(enrollment.validate().is_ok());
        assert_eq!(
            enrollment.effective_min_face_size_ratio(),
            DEFAULT_ENROLLMENT_MIN_FACE_SIZE_RATIO as f32
        );

        enrollment.min_face_size_ratio = 0.20;
        assert!(enrollment.validate().is_ok());
        assert_eq!(enrollment.effective_min_face_size_ratio(), 0.20);

        for invalid in [0.0, 0.09, 0.76, f64::NAN, f64::INFINITY] {
            enrollment.min_face_size_ratio = invalid;
            assert!(enrollment.validate().is_err());
            assert_eq!(
                enrollment.effective_min_face_size_ratio(),
                DEFAULT_ENROLLMENT_MIN_FACE_SIZE_RATIO as f32
            );
        }
    }

    #[test]
    fn storage_encrypt_templates_defaults_true_but_respects_explicit_opt_out() {
        let enabled: Config = toml_edit::de::from_str(
            r#"
            [storage]
            encrypt_templates = true
            "#,
        )
        .unwrap();
        assert!(enabled.storage.encrypt_templates);

        // Selecting a security preset must not disturb the storage table.
        let mut cfg = enabled.clone();
        cfg.security = SecurityLevel::high();
        assert!(cfg.storage.encrypt_templates);

        let absent: Config = toml_edit::de::from_str(
            r#"[security]
level = "low""#,
        )
        .unwrap();
        assert!(absent.storage.encrypt_templates);
        assert!(StorageConfig::default().encrypt_templates);
        let empty_table: Config = toml_edit::de::from_str("[storage]").unwrap();
        assert!(empty_table.storage.encrypt_templates);
        let disabled: Config =
            toml_edit::de::from_str("[storage]\nencrypt_templates = false").unwrap();
        assert!(!disabled.storage.encrypt_templates);
    }

    #[test]
    fn kwallet_is_independent_and_clamped_without_prerequisites() {
        let mut config = Config::default();
        assert!(!config.storage.unlock_kwallet);
        assert!(unknown_config_keys("[storage]\nunlock_kwallet = true").is_empty());
        for (encrypted, live) in [(false, true), (true, false), (false, false), (true, true)] {
            config.storage.unlock_kwallet = true;
            config.storage.encrypt_templates = encrypted;
            config.liveness.enabled = live;
            assert_eq!(
                config.storage.validate_keyring(&config.liveness).is_ok(),
                encrypted && live
            );
            assert_eq!(config.clamp_keyring(), !(encrypted && live));
            assert_eq!(config.storage.unlock_kwallet, encrypted && live);
            assert!(!config.storage.unlock_gnome_keyring);
        }
    }

    #[test]
    fn keyring_defaults_off_and_requires_tpm_and_liveness() {
        let mut config: Config =
            toml_edit::de::from_str("[storage]\nencrypt_templates = true").unwrap();
        assert!(!config.storage.unlock_gnome_keyring);
        config.storage.unlock_gnome_keyring = true;
        config.liveness.enabled = true;
        assert!(config.storage.validate_keyring(&config.liveness).is_ok());
        config.storage.encrypt_templates = false;
        assert!(config.storage.validate_keyring(&config.liveness).is_err());
        config.storage.encrypt_templates = true;
        config.liveness.enabled = false;
        assert!(config.storage.validate_keyring(&config.liveness).is_err());
        config.storage.unlock_gnome_keyring = false;
        assert!(config.storage.validate_keyring(&config.liveness).is_ok());
        assert!(unknown_config_keys("[storage]\nunlock_gnome_keyring = false").is_empty());
    }

    #[test]
    fn a_hand_edited_keyring_opt_in_without_prerequisites_clamps_off() {
        let mut config = Config::default();
        config.storage.unlock_gnome_keyring = true;
        config.storage.encrypt_templates = true;
        config.liveness.enabled = false;
        assert!(config.clamp_keyring());
        assert!(!config.storage.unlock_gnome_keyring);

        config.storage.unlock_gnome_keyring = true;
        config.liveness.enabled = true;
        assert!(!config.clamp_keyring(), "a valid opt-in survives");
        assert!(config.storage.unlock_gnome_keyring);

        let mut off = Config::default();
        assert!(!off.clamp_keyring(), "the default needs no clamping");
    }

    #[test]
    fn option_lists_and_labels_stay_aligned() {
        assert_eq!(SECURITY_LEVEL_OPTIONS.len(), SECURITY_LEVEL_LABELS.len());
        assert_eq!(MODEL_QUALITY_OPTIONS.len(), MODEL_QUALITY_LABELS.len());
        assert_eq!(HYBRID_POLICY_OPTIONS.len(), HYBRID_POLICY_LABELS.len());
        assert_eq!(
            START_DELAY_SCOPE_OPTIONS.len(),
            START_DELAY_SCOPE_LABELS.len()
        );
        assert_eq!(
            INFERENCE_EXECUTION_PROVIDER_OPTIONS.len(),
            INFERENCE_EXECUTION_PROVIDER_LABELS.len()
        );
        assert_eq!(
            INFERENCE_DEVICE_OPTIONS.len(),
            INFERENCE_DEVICE_LABELS.len()
        );
    }

    #[test]
    fn index_helpers_fall_back_when_unlisted() {
        assert_eq!(index_of(&SECURITY_LEVEL_OPTIONS, "high", 1), 2);
        assert_eq!(index_of(&SECURITY_LEVEL_OPTIONS, "nonsense", 1), 1);
        assert_eq!(value_at(&MODEL_QUALITY_OPTIONS, 1, "standard"), "accurate");
        assert_eq!(value_at(&MODEL_QUALITY_OPTIONS, 9, "standard"), "standard");
    }

    #[test]
    fn ir_frame_size_defaults_to_auto_negotiation() {
        let config: Config = toml_edit::de::from_str(
            r#"
            [cameras]
            rgb = "primary"
            "#,
        )
        .unwrap();

        assert_eq!(config.cameras.ir_frame_size(), None);
        config.cameras.validate().unwrap();
    }

    #[test]
    fn the_ir_frame_size_can_be_set_and_returned_to_automatic_by_key() {
        let automatic = Config::default();
        for key in [IR_FRAME_SIZE_KEY, IR_FRAME_DIMENSION_KEYS[0]] {
            assert_eq!(automatic.get_key(key).unwrap(), "auto");
        }
        let error = automatic
            .with_key("cameras.ir_frame_width", "640")
            .unwrap_err()
            .to_string();
        assert!(error.contains("cameras.ir_frame_size"), "{error}");

        let forced = automatic.with_key(IR_FRAME_SIZE_KEY, "640x480").unwrap();
        assert_eq!(forced.get_key(IR_FRAME_SIZE_KEY).unwrap(), "640x480");
        assert_eq!(forced.get_key("cameras.ir_frame_height").unwrap(), "480");
        let wider = forced.with_key("cameras.ir_frame_width", "800").unwrap();
        assert_eq!(wider.cameras.ir_frame_size(), Some((800, 480)));

        for key in [IR_FRAME_SIZE_KEY, "cameras.ir_frame_width"] {
            let cleared = forced.with_key(key, "auto").unwrap();
            assert_eq!(cleared.cameras.ir_frame_size(), None);
        }
        for invalid in ["", "640", "640x", "0x480", "640x5000", "-1x480", "wide"] {
            assert!(
                automatic.with_key(IR_FRAME_SIZE_KEY, invalid).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn explicit_ir_frame_size_is_parsed_as_a_known_key() {
        let contents = r#"
            [cameras]
            rgb = "primary"
            ir_frame_width = 340
            ir_frame_height = 340
            "#;
        let config: Config = toml_edit::de::from_str(contents).unwrap();

        config.cameras.validate().unwrap();
        assert_eq!(config.cameras.ir_frame_size(), Some((340, 340)));
        assert!(unknown_config_keys(contents).is_empty());
    }

    #[test]
    fn validate_rejects_a_partial_or_out_of_range_ir_frame_size() {
        for (width, height) in [
            (Some(340), None),
            (None, Some(340)),
            (Some(0), Some(340)),
            (Some(340), Some(MAX_IR_FRAME_DIMENSION + 1)),
        ] {
            let cameras = CameraConfig {
                ir_frame_width: width,
                ir_frame_height: height,
                ..CameraConfig::default()
            };
            assert!(cameras.validate().is_err(), "{width:?}x{height:?}");
            assert_eq!(cameras.ir_frame_size(), None, "{width:?}x{height:?}");
        }
    }

    #[test]
    fn ir_bridge_source_is_parsed_as_known_keys() {
        let contents = r#"
            [cameras]
            ir = "/dev/video42"
            ir_source_marker = "/run/surface_ir_bridge_dev"
            ir_source_driver = "ipu3-cio2"
            "#;
        let config: Config = toml_edit::de::from_str(contents).unwrap();

        config.cameras.validate().unwrap();
        let bridge = config.cameras.ir_bridge_source().unwrap();
        assert_eq!(bridge.marker, "/run/surface_ir_bridge_dev");
        assert_eq!(bridge.source_driver, Some("ipu3-cio2"));
        assert!(unknown_config_keys(contents).is_empty());
    }

    #[test]
    fn ir_bridge_source_defaults_to_none() {
        let config: Config = toml_edit::de::from_str("[cameras]\nir = \"/dev/video2\"").unwrap();

        config.cameras.validate().unwrap();
        assert!(config.cameras.ir_bridge_source().is_none());
    }

    #[test]
    fn validate_rejects_malformed_ir_bridge_source() {
        for (marker, driver) in [
            (None, Some("ipu3-cio2")),
            (Some("relative/path"), None),
            (Some("/run/marker"), Some("  ")),
            (Some("/run/marker"), Some("ipu3-cio2 ")),
        ] {
            let cameras = CameraConfig {
                ir_source_marker: marker.map(str::to_string),
                ir_source_driver: driver.map(str::to_string),
                ..CameraConfig::default()
            };
            assert!(cameras.validate().is_err(), "{marker:?} / {driver:?}");
            assert!(
                cameras.ir_bridge_source().is_none(),
                "{marker:?} / {driver:?}"
            );

            let mut requested = CameraConfig::default();
            requested.inherit_ir_bridge_source(&cameras);
            requested.validate().unwrap();
            assert!(requested.ir_source_marker.is_none());
            assert!(requested.ir_source_driver.is_none());
        }
    }

    #[test]
    fn inherit_ir_bridge_source_keeps_a_valid_pair() {
        let current = CameraConfig {
            ir_source_marker: Some("/run/surface_ir_bridge_dev".to_string()),
            ir_source_driver: Some("ipu3-cio2".to_string()),
            ..CameraConfig::default()
        };
        let mut requested = CameraConfig::default();
        requested.inherit_ir_bridge_source(&current);

        assert_eq!(requested.ir_source_marker, current.ir_source_marker);
        assert_eq!(requested.ir_source_driver, current.ir_source_driver);
    }

    #[test]
    fn inherit_nonphysical_rgb_drops_an_invalid_pair() {
        let invalid = CameraConfig {
            allow_untrusted_rgb_writers: true,
            ..CameraConfig::default()
        };
        let mut requested = CameraConfig::default();
        requested.inherit_nonphysical_rgb(&invalid);
        requested.validate().unwrap();
        assert!(!requested.allow_nonphysical_rgb);
        assert!(!requested.allow_untrusted_rgb_writers);

        let valid = CameraConfig {
            allow_nonphysical_rgb: true,
            allow_untrusted_rgb_writers: true,
            ..CameraConfig::default()
        };
        requested.inherit_nonphysical_rgb(&valid);
        assert!(requested.allow_nonphysical_rgb);
        assert!(requested.allow_untrusted_rgb_writers);
    }

    #[test]
    fn save_to_omits_an_unset_ir_frame_size_and_removes_a_cleared_one() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        let path = path.to_str().unwrap();

        Config::default().save_to(path).unwrap();
        assert!(!fs::read_to_string(path).unwrap().contains("ir_frame"));

        fs::write(
        path,
        "[cameras]\n# keep me\nir = \"/dev/video2\"\nir_frame_width = 340\nir_frame_height = 340\n",
    )
    .unwrap();
        let mut config = Config::load_from(path).unwrap();
        assert_eq!(config.cameras.ir_frame_size(), Some((340, 340)));

        config.cameras.set_ir_frame_size(None);
        config.save_to(path).unwrap();
        let saved = fs::read_to_string(path).unwrap();
        assert!(saved.contains("# keep me"), "{saved}");
        assert!(!saved.contains("ir_frame"), "{saved}");
        assert_eq!(
            Config::load_from(path).unwrap().cameras.ir_frame_size(),
            None
        );
    }
}
