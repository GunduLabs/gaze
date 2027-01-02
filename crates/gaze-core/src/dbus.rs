// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

#![allow(unreachable_patterns)]
use crate::config::{
    AuthConfig, CameraConfig, CameraSources, Config, EnrollmentConfig, InferenceConfig,
    LivenessConfig, SecurityLevel,
};
use crate::init::InitSystem;
use serde::{Deserialize, Serialize};
use tracing::warn;
use zbus::proxy;
use zbus::{OwnedVariant, Type, Variant};

use strum_macros::{AsRefStr, Display, EnumString, VariantNames};

/// Defines the stable wire layout for Config properties. Keep this type unchanged
/// when adding settings because daemon and client packages may be upgraded separately.
#[derive(Clone, Debug, Serialize, Deserialize, Variant, OwnedVariant, Type)]
pub struct DbusConfig {
    inference: DbusInferenceConfig,
    security: DbusSecurityLevel,
    cameras: DbusCameraConfig,
    auth: DbusAuthConfig,
    enrollment: DbusEnrollmentConfig,
    liveness: DbusLivenessConfig,
    storage: DbusStorageConfig,
}

#[derive(Clone, Debug, Serialize, Deserialize, Variant, OwnedVariant, Type)]
struct DbusInferenceConfig {
    execution_provider: String,
    device: String,
}

impl From<InferenceConfig> for DbusInferenceConfig {
    fn from(inference: InferenceConfig) -> Self {
        Self {
            execution_provider: inference.execution_provider,
            device: inference.device,
        }
    }
}

impl From<DbusInferenceConfig> for InferenceConfig {
    fn from(inference: DbusInferenceConfig) -> Self {
        Self {
            execution_provider: inference.execution_provider,
            device: inference.device,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Variant, OwnedVariant, Type)]
struct DbusSecurityLevel {
    level: String,
    detector: String,
    recognizer: String,
    rgb_threshold: f64,
    ir_threshold: f64,
    hybrid_policy: String,
}

impl From<SecurityLevel> for DbusSecurityLevel {
    fn from(security: SecurityLevel) -> Self {
        Self {
            level: security.level,
            detector: security.detector,
            recognizer: security.recognizer,
            rgb_threshold: security.rgb_threshold,
            ir_threshold: security.ir_threshold,
            hybrid_policy: security.hybrid_policy,
        }
    }
}

impl From<DbusSecurityLevel> for SecurityLevel {
    fn from(security: DbusSecurityLevel) -> Self {
        Self {
            level: security.level,
            detector: security.detector,
            recognizer: security.recognizer,
            rgb_threshold: security.rgb_threshold,
            ir_threshold: security.ir_threshold,
            hybrid_policy: security.hybrid_policy,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Variant, OwnedVariant, Type)]
struct DbusAuthConfig {
    abort_if_ssh: bool,
    abort_if_lid_closed: bool,
    abort_before_first_resume: bool,
    require_confirmation_lock_screen: bool,
    require_confirmation_elevation: bool,
    resume_grace_ms: u64,
    start_delay_ms: u64,
    start_delay_scope: String,
}

impl From<AuthConfig> for DbusAuthConfig {
    fn from(auth: AuthConfig) -> Self {
        Self {
            abort_if_ssh: auth.abort_if_ssh,
            abort_if_lid_closed: auth.abort_if_lid_closed,
            abort_before_first_resume: auth.abort_before_first_resume,
            require_confirmation_lock_screen: auth.require_confirmation_lock_screen,
            require_confirmation_elevation: auth.require_confirmation_elevation,
            resume_grace_ms: auth.resume_grace_ms,
            start_delay_ms: auth.start_delay_ms,
            start_delay_scope: auth.start_delay_scope,
        }
    }
}

impl From<DbusAuthConfig> for AuthConfig {
    fn from(auth: DbusAuthConfig) -> Self {
        Self {
            abort_if_ssh: auth.abort_if_ssh,
            ssh_trusted_hosts: Vec::new(),
            abort_if_lid_closed: auth.abort_if_lid_closed,
            abort_before_first_resume: auth.abort_before_first_resume,
            require_confirmation_lock_screen: auth.require_confirmation_lock_screen,
            require_confirmation_elevation: auth.require_confirmation_elevation,
            require_attention: false,
            prewarm_ir_on_resume: false,
            resume_grace_ms: auth.resume_grace_ms,
            start_delay_ms: auth.start_delay_ms,
            start_delay_scope: auth.start_delay_scope,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Variant, OwnedVariant, Type)]
struct DbusEnrollmentConfig {
    max_templates: u32,
    min_face_size_ratio: f64,
}

impl From<EnrollmentConfig> for DbusEnrollmentConfig {
    fn from(enrollment: EnrollmentConfig) -> Self {
        Self {
            max_templates: enrollment.max_templates,
            min_face_size_ratio: enrollment.min_face_size_ratio,
        }
    }
}

impl From<DbusEnrollmentConfig> for EnrollmentConfig {
    fn from(enrollment: DbusEnrollmentConfig) -> Self {
        Self {
            max_templates: enrollment.max_templates,
            min_face_size_ratio: enrollment.min_face_size_ratio,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Variant, OwnedVariant, Type)]
struct DbusLivenessConfig {
    enabled: bool,
    threshold: f64,
    max_seconds: f64,
}

impl From<LivenessConfig> for DbusLivenessConfig {
    fn from(liveness: LivenessConfig) -> Self {
        Self {
            enabled: liveness.enabled,
            threshold: liveness.threshold,
            max_seconds: liveness.max_seconds,
        }
    }
}

impl From<DbusLivenessConfig> for LivenessConfig {
    fn from(liveness: DbusLivenessConfig) -> Self {
        Self {
            enabled: liveness.enabled,
            threshold: liveness.threshold,
            max_seconds: liveness.max_seconds,
            ..LivenessConfig::default()
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Variant, OwnedVariant, Type)]
struct DbusCameraConfig {
    rgb: String,
    ir: String,
    emitter_enabled: bool,
    dark_luma_threshold: u8,
    parallel_capture: String,
}

impl From<CameraConfig> for DbusCameraConfig {
    fn from(cameras: CameraConfig) -> Self {
        Self {
            // Preserve the stable string field on the wire. Lists use TOML array
            // syntax; ordinary source strings are unchanged.
            rgb: match cameras.rgb {
                CameraSources::Single(source) => source,
                CameraSources::Ordered(sources) => toml_edit::Array::from_iter(sources).to_string(),
            },
            ir: cameras.ir,
            emitter_enabled: cameras.emitter_enabled,
            dark_luma_threshold: cameras.dark_luma_threshold,
            parallel_capture: cameras.parallel_capture,
        }
    }
}

impl From<DbusCameraConfig> for CameraConfig {
    fn from(cameras: DbusCameraConfig) -> Self {
        let rgb = if cameras.rgb.trim_start().starts_with('[') {
            toml_edit::de::from_str::<CameraConfig>(&format!("rgb = {}", cameras.rgb))
                .map(|config| config.rgb)
                .unwrap_or_else(|_| cameras.rgb.into())
        } else {
            cameras.rgb.into()
        };
        Self {
            rgb,
            allow_nonphysical_rgb: false,
            allow_untrusted_rgb_writers: false,
            ir: cameras.ir,
            ir_frame_width: None,
            ir_frame_height: None,
            ir_source_marker: None,
            ir_source_driver: None,
            emitter_enabled: cameras.emitter_enabled,
            dark_luma_threshold: cameras.dark_luma_threshold,
            parallel_capture: cameras.parallel_capture,
            auto_rotate: true,
            fallback: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Variant, OwnedVariant, Type)]
struct DbusStorageConfig {
    encrypt_templates: bool,
}

impl From<Config> for DbusConfig {
    fn from(config: Config) -> Self {
        Self {
            inference: config.inference.into(),
            security: config.security.into(),
            cameras: config.cameras.into(),
            auth: config.auth.into(),
            enrollment: config.enrollment.into(),
            liveness: config.liveness.into(),
            storage: DbusStorageConfig {
                encrypt_templates: config.storage.encrypt_templates,
            },
        }
    }
}

impl From<DbusConfig> for Config {
    fn from(config: DbusConfig) -> Self {
        Self {
            version: crate::config::CONFIG_VERSION,
            inference: config.inference.into(),
            security: config.security.into(),
            cameras: config.cameras.into(),
            auth: config.auth.into(),
            enrollment: config.enrollment.into(),
            liveness: config.liveness.into(),
            storage: crate::config::StorageConfig {
                encrypt_templates: config.storage.encrypt_templates,
                unlock_gnome_keyring: false,
                unlock_kwallet: false,
            },
            duress: crate::config::DuressConfig::default(),
        }
    }
}

#[derive(
    Clone,
    Copy,
    Debug,
    Serialize,
    Deserialize,
    Type,
    PartialEq,
    Eq,
    Display,
    EnumString,
    AsRefStr,
    VariantNames,
)]
#[zbus(signature = "s")]
#[serde(rename_all = "kebab-case")]
pub enum CaptureStatus {
    #[strum(serialize = "Camera is not in use...")]
    Unused,
    #[strum(serialize = "Please look at the camera...")]
    NoFace,
    #[strum(serialize = "Need more light...")]
    TooDark,
    #[strum(serialize = "Face is clipped. Please move back...")]
    Clipped,
    #[strum(serialize = "Please center your face...")]
    NotCentered,
    #[strum(serialize = "Please come closer...")]
    TooFar,
    #[strum(serialize = "Please back up...")]
    TooClose,
    #[strum(serialize = "Hold still...")]
    Ready,
    #[strum(serialize = "Hold still...")]
    Usable,
}

impl CaptureStatus {
    pub fn priority(self) -> u8 {
        match self {
            Self::Usable => 5,
            Self::Ready => 4,
            Self::NotCentered | Self::TooFar | Self::TooClose | Self::Clipped => 3,
            Self::TooDark => 2,
            Self::NoFace => 1,
            Self::Unused => 0,
        }
    }

    pub fn indicates_face(self) -> bool {
        self.priority() >= Self::Clipped.priority()
    }

    pub fn is_framing_hint(self) -> bool {
        matches!(
            self,
            Self::Clipped | Self::NotCentered | Self::TooFar | Self::TooClose
        )
    }
}

#[derive(
    Clone,
    Copy,
    Debug,
    Serialize,
    Deserialize,
    Type,
    PartialEq,
    Eq,
    Display,
    EnumString,
    AsRefStr,
    VariantNames,
)]
#[zbus(signature = "s")]
#[serde(rename_all = "kebab-case")]
pub enum EnrollPrompt {
    #[strum(serialize = "Face the camera")]
    LookStraight,
    #[strum(serialize = "Tilt your face slightly up")]
    LookUp,
    #[strum(serialize = "Tilt your face slightly down")]
    LookDown,
    #[strum(serialize = "Turn your face slightly left")]
    LookLeft,
    #[strum(serialize = "Turn your face slightly right")]
    LookRight,
    #[strum(serialize = "Database error during enrollment")]
    DbFailed,
    #[strum(serialize = "Camera error during enrollment")]
    CameraFailed,
    #[strum(serialize = "Enrollment cancelled")]
    Cancelled,
    #[strum(serialize = "Captured")]
    Captured,
    #[strum(serialize = "Completed")]
    Completed,
}

#[derive(
    Clone,
    Copy,
    Debug,
    Serialize,
    Deserialize,
    Type,
    PartialEq,
    Eq,
    Display,
    EnumString,
    AsRefStr,
    VariantNames,
)]
#[zbus(signature = "s")]
#[serde(rename_all = "kebab-case")]
pub enum VerifyResult {
    VerifyMatch,
    VerifyNoMatch,
}

pub const GAZE_MSG_LOOK_CAMERA: &str = "GAZE_MSG_LOOK_CAMERA";
pub const GAZE_MSG_LOOK_OR_PASSWORD: &str = "GAZE_MSG_LOOK_OR_PASSWORD";
pub const GAZE_MSG_FACE_VERIFIED: &str = "GAZE_MSG_FACE_VERIFIED";
pub const GAZE_REQUIRE_CONFIRMATION: &str = "GAZE_REQUIRE_CONFIRMATION";
pub const GAZE_CONFIRMED: &str = "GAZE_CONFIRMED";
pub const GAZE_CANCEL: &str = "GAZE_CANCEL";
pub const GAZE_MSG_FACE_NOT_RECOGNIZED: &str = "GAZE_MSG_FACE_NOT_RECOGNIZED";
pub const GAZE_MSG_FACE_NOT_DETECTED: &str = "GAZE_MSG_FACE_NOT_DETECTED";
pub const GAZE_MSG_FACE_TOO_DARK: &str = "GAZE_MSG_FACE_TOO_DARK";
pub const GAZE_MSG_FACE_TIMED_OUT: &str = "GAZE_MSG_FACE_TIMED_OUT";
pub const GAZE_MSG_FACE_UNAVAILABLE: &str = "GAZE_MSG_FACE_UNAVAILABLE";
pub const GAZE_MSG_KEYRING_UNAVAILABLE: &str = "GAZE_MSG_KEYRING_UNAVAILABLE";
pub const GAZE_MSG_PASSWORD_REQUIRED: &str = "GAZE_MSG_PASSWORD_REQUIRED";
pub const FACE_BARRED_FOR_ADMIN_PROMPT: &str =
    "changing Gaze's own settings or faces needs a password, not a face match";

#[derive(Clone, Debug, Serialize, Deserialize, Variant, OwnedVariant, Type)]
pub struct BenchmarkResult {
    pub component: String,
    pub execution_provider: String,
    pub device: String,
    pub requested_execution_provider: String,
    pub requested_device: String,
    pub fallback_reason: String,
    pub mean_ms: f64,
    pub p95_ms: f64,
    pub min_ms: f64,
    pub fps: f64,
}

impl BenchmarkResult {
    pub fn ran_as_configured(&self) -> bool {
        self.fallback_reason.is_empty()
            && (self.execution_provider == self.requested_execution_provider
                || (self.requested_execution_provider == "auto"
                    && matches!(self.execution_provider.as_str(), "openvino" | "vitis")))
            && self.device == self.requested_device
    }
}

pub fn dbus_error_message(err: &zbus::Error) -> String {
    let text = err.to_string();
    if let Some((_, inner)) = text.split_once(':') {
        return inner.trim().to_string();
    }
    text
}

pub fn dbus_is_access_denied(err: &zbus::Error) -> bool {
    err.to_string().contains("AccessDenied")
}

pub fn dbus_is_file_not_found(err: &zbus::Error) -> bool {
    err.to_string().contains("FileNotFound")
}

pub fn dbus_is_not_activatable(err: &zbus::Error) -> bool {
    let s = err.to_string();
    s.contains("not activatable") || s.contains("ServiceUnknown") || s.contains("NameHasNoOwner")
}

pub fn dbus_is_unknown_method(err: &zbus::Error) -> bool {
    err.to_string().contains("UnknownMethod")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonState {
    Starting,
    Failed,
    Disabled,
    Stopped,
    NotInstalled,
}

impl DaemonState {
    pub fn from_unit(
        load_state: &str,
        active_state: &str,
        sub_state: &str,
        file_state: &str,
    ) -> Self {
        if load_state == "not-found" {
            return Self::NotInstalled;
        }
        match active_state {
            "failed" => Self::Failed,
            _ if sub_state == "auto-restart" => Self::Failed,
            "active" | "activating" | "reloading" => Self::Starting,
            _ if matches!(file_state, "disabled" | "masked" | "masked-runtime") => Self::Disabled,
            _ => Self::Stopped,
        }
    }
}

impl DaemonState {
    pub fn problem_and_fix(self, init: InitSystem) -> (&'static str, String) {
        match self {
            Self::Starting => (
                "gazed is starting but is not on the bus yet (its first start downloads face models)",
                format!(
                    "Wait a minute and try again; `{}` shows its progress.",
                    init.follow_logs()
                ),
            ),
            Self::Failed => (
                "gazed stopped with an error",
                format!(
                    "Run `{}` to see why, then `{}`.",
                    init.logs(50),
                    init.restart()
                ),
            ),
            Self::Disabled => ("gazed is disabled", format!("Run `{}`.", init.enable_now())),
            Self::Stopped => ("gazed is not running", format!("Run `{}`.", init.start())),
            Self::NotInstalled => (
                "the gazed service is not installed",
                "Install the gaze package for your distribution.".to_string(),
            ),
        }
    }
}

pub async fn daemon_unavailable_hint(connection: &zbus::Connection) -> (String, String) {
    if !crate::cpu::supports_inference() {
        return (
            crate::cpu::UNSUPPORTED_CPU_MESSAGE.to_string(),
            crate::cpu::UNSUPPORTED_CPU_FIX.to_string(),
        );
    }
    let init = InitSystem::detect();
    match gazed_unit_state_on(connection).await {
        Ok(state) => {
            let (problem, fix) = state.problem_and_fix(init);
            (problem.to_string(), fix)
        }
        Err(_) => (
            "gazed is not on the system bus".to_string(),
            format!("Run `{}`, then `gaze doctor`.", init.start()),
        ),
    }
}

pub async fn gazed_unit_state_on(connection: &zbus::Connection) -> anyhow::Result<DaemonState> {
    if InitSystem::detect() == InitSystem::Dinit {
        return Ok(crate::init::dinit_gazed_state());
    }
    let manager = zbus::Proxy::new(
        connection,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .await?;
    let path: zbus::OwnedObjectPath = manager.call("LoadUnit", &("gazed.service",)).await?;
    let unit = zbus::Proxy::new(
        connection,
        "org.freedesktop.systemd1",
        path,
        "org.freedesktop.systemd1.Unit",
    )
    .await?;
    let load_state: String = unit.get_property("LoadState").await?;
    let active_state: String = unit.get_property("ActiveState").await?;
    let sub_state: String = unit.get_property("SubState").await?;
    let file_state: String = unit.get_property("UnitFileState").await?;
    Ok(DaemonState::from_unit(
        &load_state,
        &active_state,
        &sub_state,
        &file_state,
    ))
}

/// Verification client deadline; the daemon expires first.
/// Reaching this deadline means it stopped answering, not that it rejected a face.
pub const VERIFY_CLIENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
pub const ENROLLMENT_CLIENT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(240);

pub fn verify_client_timeout(config: &Config) -> std::time::Duration {
    VERIFY_CLIENT_TIMEOUT + config.liveness.time_beyond_default() + config.cameras.fallback_budget()
}

pub async fn load_verify_client_timeout(proxy: &GazeProxy<'_>) -> std::time::Duration {
    match proxy.verify_timeout_ms().await {
        Ok(ms) => std::time::Duration::from_millis(ms.into()),
        Err(_) => verify_client_timeout(&Config::load().unwrap_or_default()),
    }
}

pub async fn connect_gaze() -> zbus::Result<GazeProxy<'static>> {
    trusted_gaze_proxy_on(&connect_system_bus().await?).await
}

pub async fn connect_system_bus() -> zbus::Result<zbus::Connection> {
    // PAM hosts must never interpret caller-controlled bus addresses, including unixexec.
    zbus::connection::Builder::address("unix:path=/run/dbus/system_bus_socket")
        .build()
        .await
}

pub async fn trusted_gaze_proxy_on(
    connection: &zbus::Connection,
) -> zbus::Result<GazeProxy<'static>> {
    let bus = zbus::fdo::DBusProxy::new(connection).await?;
    let owner = bus.get_name_owner("com.gundulabs.Gaze".try_into()?).await?;
    let uid = bus.get_connection_unix_user(owner.clone().into()).await?;
    if uid != 0 {
        return Err(zbus::fdo::Error::AccessDenied("gazed must be owned by uid 0".into()).into());
    }
    // Pin the checked owner so a subsequent name takeover cannot redirect PAM requests.
    GazeProxy::builder(connection)
        .destination(owner)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
}

pub async fn try_benchmark_from_daemon(
    proxy: &GazeProxy<'_>,
) -> anyhow::Result<Option<Vec<BenchmarkResult>>> {
    let reply = proxy
        .inner()
        .call_method("Benchmark", &())
        .await
        .map_err(|e| anyhow::anyhow!("{}", dbus_error_message(&e)))?;
    benchmark_from_reply(&reply.body())
}

pub fn benchmark_from_reply(
    body: &zbus::message::Body,
) -> anyhow::Result<Option<Vec<BenchmarkResult>>> {
    let expected = <Vec<BenchmarkResult> as Type>::SIGNATURE;
    let actual = body.signature();
    if actual != expected {
        warn!(
            %actual,
            %expected,
            "daemon benchmark layout does not match this build; restart gazed"
        );
        return Ok(None);
    }

    body.deserialize::<Vec<BenchmarkResult>>()
        .map(Some)
        .map_err(|e| anyhow::anyhow!("Failed to decode benchmark results: {e}"))
}

pub async fn try_load_config_from_daemon(proxy: &GazeProxy<'_>) -> anyhow::Result<Option<Config>> {
    let raw = match raw_property(proxy, "Config").await {
        Ok(raw) => raw,
        Err(e) => return Err(anyhow::Error::new(e).context("Failed to read config property")),
    };
    config_from_property(raw)
}

async fn raw_property(proxy: &GazeProxy<'_>, name: &str) -> zbus::Result<OwnedVariant> {
    let inner = proxy.inner();
    let reply = inner
        .connection()
        .call_method(
            Some(inner.destination()),
            inner.path(),
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(inner.interface(), name),
        )
        .await?;
    reply.body().deserialize::<OwnedVariant>()
}

pub fn config_from_property(raw: OwnedVariant) -> anyhow::Result<Option<Config>> {
    let expected = <DbusConfig as Type>::SIGNATURE;
    let actual = raw.value_signature();
    if actual != expected {
        warn!(
            %actual,
            %expected,
            "daemon config layout does not match this build; restart gazed"
        );
        return Ok(None);
    }

    DbusConfig::try_from(raw)
        .map(Config::from)
        .map(Some)
        .map_err(|e| anyhow::anyhow!("Failed to decode config property: {e}"))
}

/// Decode a complete update while preserving the legacy Config property's wire format.
pub fn config_update_from_property(
    raw: OwnedVariant,
    unlock_gnome_keyring: bool,
) -> anyhow::Result<Config> {
    let mut config = config_from_property(raw)?
        .ok_or_else(|| anyhow::anyhow!("incompatible configuration layout"))?;
    config.storage.unlock_gnome_keyring = unlock_gnome_keyring;
    config.storage.validate_keyring(&config.liveness)?;
    Ok(config)
}

pub fn config_from_toml(text: &str) -> anyhow::Result<Config> {
    toml_edit::de::from_str(text)
        .map_err(|e| anyhow::anyhow!("Failed to decode the daemon's configuration: {e}"))
}

pub async fn load_config_from_daemon(proxy: &GazeProxy<'_>) -> anyhow::Result<Config> {
    try_load_config_from_daemon(proxy).await?.ok_or_else(|| {
        anyhow::anyhow!(
            "The running daemon predates this build and sends a config layout it \
             cannot read. Restart it with `{}`.",
            InitSystem::detect().restart()
        )
    })
}

/// Returns the camera settings including the fallbacks, which the `Config` property cannot carry.
pub async fn load_cameras_from_daemon(proxy: &GazeProxy<'_>) -> anyhow::Result<CameraConfig> {
    match proxy.config_toml().await {
        Ok(text) => Ok(config_from_toml(&text)?.cameras),
        Err(error) if dbus_is_unknown_method(&error) => {
            let mut cameras = load_config_from_daemon(proxy).await?.cameras;
            if let Ok(local) = Config::load() {
                cameras.inherit_fallback(&local.cameras);
            }
            Ok(cameras)
        }
        Err(error) => Err(anyhow::Error::new(error).context("Failed to read the configuration")),
    }
}

#[derive(Clone, Copy, Default)]
pub struct KeyringSupport {
    pub gnome: bool,
    pub kwallet: bool,
}

/// Returns the complete config and the credential backends supported by the daemon.
/// Older daemons report the option as disabled and unsupported.
pub async fn load_config_with_keyring_from_daemon(
    proxy: &GazeProxy<'_>,
) -> anyhow::Result<(Config, KeyringSupport)> {
    let mut config = match proxy.config_toml().await {
        Ok(text) => config_from_toml(&text)?,
        Err(error) if dbus_is_unknown_method(&error) => load_config_from_daemon(proxy).await?,
        Err(error) => {
            return Err(anyhow::Error::new(error).context("Failed to read the configuration"));
        }
    };
    let gnome = match proxy.keyring_enabled().await {
        Ok(enabled) => {
            config.storage.unlock_gnome_keyring = enabled;
            true
        }
        Err(error) if dbus_is_unknown_method(&error) => false,
        Err(error) => {
            return Err(anyhow::anyhow!(
                "Failed to read GNOME Keyring configuration: {}",
                error
            ));
        }
    };
    let kwallet = match proxy.kwallet_enabled().await {
        Ok(enabled) => {
            config.storage.unlock_kwallet = enabled;
            true
        }
        Err(error) if dbus_is_unknown_method(&error) => false,
        Err(error) => {
            return Err(anyhow::anyhow!(
                "Failed to read KWallet configuration: {error}"
            ));
        }
    };
    match proxy.ir_frame_size().await {
        Ok((width, height)) => config
            .cameras
            .set_ir_frame_size((width > 0 && height > 0).then_some((width, height))),
        Err(error) if dbus_is_unknown_method(&error) => {}
        Err(error) => {
            return Err(anyhow::anyhow!("Failed to read the IR frame size: {error}"));
        }
    }
    Ok((config, KeyringSupport { gnome, kwallet }))
}

async fn apply_ir_frame_size_to_daemon(
    proxy: &GazeProxy<'_>,
    config: &Config,
) -> anyhow::Result<()> {
    config.cameras.validate()?;
    let size = config.cameras.ir_frame_size();
    let (width, height) = size.unwrap_or((0, 0));
    match proxy.set_ir_frame_size(width, height).await {
        Ok(()) => Ok(()),
        Err(error) if dbus_is_unknown_method(&error) && size.is_none() => Ok(()),
        Err(error) if dbus_is_unknown_method(&error) => Err(anyhow::anyhow!(
            "The running daemon does not support an IR frame size override. \
             Update gazed or set the IR frame size to automatic."
        )),
        Err(error) => Err(anyhow::anyhow!("Failed to set the IR frame size: {error}")),
    }
}

pub async fn apply_config_to_daemon(proxy: &GazeProxy<'_>, config: &Config) -> anyhow::Result<()> {
    apply_ir_frame_size_to_daemon(proxy, config).await?;
    proxy.set_config(config.clone().into()).await.map_err(|e| {
        anyhow::anyhow!(
            "gazed did not apply the configuration: {}",
            dbus_error_message(&e)
        )
    })
}

pub async fn apply_config_with_keyring_to_daemon(
    proxy: &GazeProxy<'_>,
    config: &Config,
) -> anyhow::Result<()> {
    config.cameras.validate()?;
    let unlock_gnome_keyring = config.storage.unlock_gnome_keyring;
    let unlock_kwallet = config.storage.unlock_kwallet;
    let (width, height) = config.cameras.ir_frame_size().unwrap_or((0, 0));
    let wire = OwnedVariant::try_from(DbusConfig::from(config.clone()))?;
    match proxy
        .set_config_with_ir_frame_size(
            wire.try_clone()?,
            unlock_gnome_keyring,
            unlock_kwallet,
            width,
            height,
        )
        .await
    {
        Ok(()) => return Ok(()),
        Err(error) if dbus_is_unknown_method(&error) => {}
        Err(error) => {
            return Err(anyhow::anyhow!(
                "gazed did not apply the configuration: {}",
                dbus_error_message(&error)
            ));
        }
    }

    apply_ir_frame_size_to_daemon(proxy, config).await?;
    match proxy
        .set_config_with_wallets(wire.try_clone()?, unlock_gnome_keyring, unlock_kwallet)
        .await
    {
        Ok(()) => return Ok(()),
        Err(error) if dbus_is_unknown_method(&error) && !unlock_kwallet => {}
        Err(error) => {
            return Err(anyhow::anyhow!(
                "gazed did not apply the configuration: {}",
                dbus_error_message(&error)
            ));
        }
    }
    proxy
        .set_config_with_keyring(wire, unlock_gnome_keyring)
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "gazed did not apply the configuration: {}",
                dbus_error_message(&e)
            )
        })
}

pub async fn apply_config_changes_to_daemon(
    proxy: &GazeProxy<'_>,
    base: &Config,
    config: &Config,
    keyring_supported: bool,
) -> anyhow::Result<()> {
    config.cameras.validate()?;
    match proxy.update_config(config.changes_since(base)?).await {
        Ok(()) => Ok(()),
        Err(error) if dbus_is_unknown_method(&error) && keyring_supported => {
            apply_config_with_keyring_to_daemon(proxy, config).await
        }
        Err(error) if dbus_is_unknown_method(&error) => apply_config_to_daemon(proxy, config).await,
        Err(error) => Err(anyhow::anyhow!(
            "gazed did not apply the configuration: {}",
            dbus_error_message(&error)
        )),
    }
}

pub async fn get_pam_internal(proxy: &GazeProxy<'_>) -> Vec<String> {
    proxy.pam_internal().await.unwrap_or_default()
}

pub const LOGIN_SESSION_PATH_PREFIX: &str = "/org/freedesktop/login1/session";

#[derive(Clone, Debug)]
pub struct ActiveSession {
    pub uid: u32,
    pub class: String,
    pub path: String,
}

impl ActiveSession {
    pub fn is_greeter(&self) -> bool {
        self.class == "greeter"
    }
}

pub async fn active_session_uid_and_class_on(
    connection: &zbus::Connection,
) -> anyhow::Result<(u32, String)> {
    let session = active_session_on(connection).await?;
    Ok((session.uid, session.class))
}

/// `Ok(None)` means logind answered and the seat has no active session. `Err` means the lookup
/// failed, which is not an idle seat: a bystander's session may be active and simply unreadable.
pub async fn active_session_lookup_on(
    connection: &zbus::Connection,
) -> anyhow::Result<Option<ActiveSession>> {
    let proxy = zbus::Proxy::new(
        connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1/seat/seat0",
        "org.freedesktop.login1.Seat",
    )
    .await?;
    let active_session: (String, zbus::OwnedObjectPath) =
        proxy.get_property("ActiveSession").await?;
    let path = active_session.1.to_string();
    // logind reports an empty id on the root path when the active VT holds no session.
    if active_session.0.is_empty() || path == "/" {
        return Ok(None);
    }

    let session_proxy = zbus::Proxy::new(
        connection,
        "org.freedesktop.login1",
        active_session.1,
        "org.freedesktop.login1.Session",
    )
    .await?;
    let user: (u32, zbus::OwnedObjectPath) = session_proxy.get_property("User").await?;
    let class: String = session_proxy.get_property("Class").await?;

    Ok(Some(ActiveSession {
        uid: user.0,
        class,
        path,
    }))
}

pub async fn active_session_on(connection: &zbus::Connection) -> anyhow::Result<ActiveSession> {
    active_session_lookup_on(connection)
        .await?
        .ok_or_else(|| anyhow::anyhow!("seat0 has no active session"))
}

/// Returns every seat0 session's uid, including background sessions.
/// An empty ActiveSession on the foreground VT does not mean the seat is unoccupied.
pub async fn seat0_session_uids_on(connection: &zbus::Connection) -> anyhow::Result<Vec<u32>> {
    let proxy = zbus::Proxy::new(
        connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    let sessions: Vec<(String, u32, String, String, zbus::OwnedObjectPath)> =
        proxy.call("ListSessions", &()).await?;

    let mut uids = Vec::new();
    for (_, uid, _, seat, path) in sessions {
        if seat != "seat0" {
            continue;
        }
        // A session logind is still tearing down holds nothing, so counting it would keep the
        // seat looking busy for a while after the user logged out.
        if session_is_closing(connection, &path).await {
            continue;
        }
        uids.push(uid);
    }
    Ok(uids)
}

/// Checks whether logind marks the session owning `pid` as remote.
/// An unreachable logind or missing session is an error, never evidence of locality.
pub async fn session_is_remote_on(connection: &zbus::Connection, pid: u32) -> anyhow::Result<bool> {
    let proxy = zbus::Proxy::new(
        connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    let path: zbus::OwnedObjectPath = proxy.call("GetSessionByPID", &(pid,)).await?;
    let session_proxy = zbus::Proxy::new(
        connection,
        "org.freedesktop.login1",
        path,
        "org.freedesktop.login1.Session",
    )
    .await?;
    Ok(session_proxy.get_property("Remote").await?)
}

/// The object path of every session logind currently knows about, on any seat.
pub async fn session_paths_on(connection: &zbus::Connection) -> anyhow::Result<Vec<String>> {
    let proxy = zbus::Proxy::new(
        connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    let sessions: Vec<(String, u32, String, String, zbus::OwnedObjectPath)> =
        proxy.call("ListSessions", &()).await?;

    Ok(sessions
        .into_iter()
        .map(|(_, _, _, _, path)| path.to_string())
        .collect())
}

/// The `RemoteHost` of the first live remote session of `uid` from a host `trusted` does not
/// accept, or `None` when there is no such session. An empty host means it could not be read.
pub async fn uid_remote_session_host_on(
    connection: &zbus::Connection,
    uid: u32,
    trusted: impl Fn(&str) -> bool,
) -> anyhow::Result<Option<String>> {
    let proxy = zbus::Proxy::new(
        connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    let sessions: Vec<(String, u32, String, String, zbus::OwnedObjectPath)> =
        proxy.call("ListSessions", &()).await?;
    for (_, session_uid, _, _, path) in sessions {
        if session_uid != uid || session_is_closing(connection, &path).await {
            continue;
        }
        let host = match zbus::Proxy::new(
            connection,
            "org.freedesktop.login1",
            path,
            "org.freedesktop.login1.Session",
        )
        .await
        {
            Ok(session) => {
                if !session.get_property::<bool>("Remote").await.unwrap_or(true) {
                    continue;
                }
                session
                    .get_property::<String>("RemoteHost")
                    .await
                    .unwrap_or_default()
            }
            Err(_) => String::new(),
        };
        if !trusted(&host) {
            return Ok(Some(host));
        }
    }
    Ok(None)
}

/// Treats an unreadable session as live, so a failed lookup keeps the seat looking occupied.
async fn session_is_closing(connection: &zbus::Connection, path: &zbus::OwnedObjectPath) -> bool {
    let Ok(proxy) = zbus::Proxy::new(
        connection,
        "org.freedesktop.login1",
        path.clone(),
        "org.freedesktop.login1.Session",
    )
    .await
    else {
        return false;
    };
    matches!(
        proxy.get_property::<String>("State").await.as_deref(),
        Ok("closing")
    )
}

#[proxy(
    interface = "com.gundulabs.Gaze",
    default_service = "com.gundulabs.Gaze",
    default_path = "/com/gundulabs/Gaze"
)]
pub trait Gaze {
    async fn authorize_enrollment(&self) -> zbus::Result<()>;
    async fn authorize_settings(&self) -> zbus::Result<()>;
    async fn claim(&self, username: &str) -> zbus::Result<()>;
    async fn release(&self) -> zbus::Result<()>;

    async fn register_extension(&self, active: bool) -> zbus::Result<()>;

    async fn verify_start(&self, face_name: &str) -> zbus::Result<()>;
    async fn verify_start_for(&self, face_name: &str, pam_service: &str) -> zbus::Result<()>;
    async fn verify_start_for_keyring(&self) -> zbus::Result<()>;
    async fn verify_stop(&self) -> zbus::Result<()>;

    async fn keyring_enabled(&self) -> zbus::Result<bool>;
    async fn kwallet_enabled(&self) -> zbus::Result<bool>;
    async fn ir_frame_size(&self) -> zbus::Result<(u32, u32)>;
    async fn config_toml(&self) -> zbus::Result<String>;
    async fn verify_timeout_ms(&self) -> zbus::Result<u32>;

    #[zbus(allow_interactive_auth)]
    async fn set_ir_frame_size(&self, width: u32, height: u32) -> zbus::Result<()>;
    async fn verify_start_for_kwallet(&self, pam_service: &str) -> zbus::Result<()>;

    #[zbus(allow_interactive_auth)]
    async fn set_config_with_wallets(
        &self,
        config: OwnedVariant,
        unlock_gnome_keyring: bool,
        unlock_kwallet: bool,
    ) -> zbus::Result<()>;

    #[zbus(allow_interactive_auth)]
    async fn set_config_with_ir_frame_size(
        &self,
        config: OwnedVariant,
        unlock_gnome_keyring: bool,
        unlock_kwallet: bool,
        width: u32,
        height: u32,
    ) -> zbus::Result<()>;

    #[zbus(allow_interactive_auth)]
    async fn update_config(&self, changes: Vec<(String, String)>) -> zbus::Result<()>;

    async fn enroll_start(&self, face_name: &str) -> zbus::Result<()>;
    async fn enroll_start_on(&self, face_name: &str, camera_system: u32) -> zbus::Result<()>;
    async fn enroll_stop(&self) -> zbus::Result<()>;

    async fn list_faces(&self, username: &str) -> zbus::Result<Vec<(String, u32, bool, bool)>>;
    async fn stale_faces(&self, username: &str) -> zbus::Result<Vec<String>>;
    async fn improvable_faces(&self, username: &str) -> zbus::Result<Vec<String>>;
    async fn has_enrolled_faces(&self, username: &str) -> zbus::Result<bool>;
    async fn credential_status(&self, username: &str) -> zbus::Result<(bool, bool)>;
    async fn is_camera_available(&self) -> zbus::Result<bool>;
    async fn benchmark(&self) -> zbus::Result<Vec<BenchmarkResult>>;
    async fn delete_face(&self, username: &str, face_name: &str) -> zbus::Result<bool>;
    async fn rename_face(
        &self,
        username: &str,
        old_face_name: &str,
        new_face_name: &str,
    ) -> zbus::Result<bool>;
    async fn delete_faces(&self, username: &str) -> zbus::Result<bool>;
    async fn duress_locked(&self, username: &str) -> zbus::Result<bool>;
    async fn clear_duress(&self, username: &str) -> zbus::Result<bool>;

    #[zbus(property)]
    fn config(&self) -> zbus::Result<DbusConfig>;

    #[zbus(property)]
    fn set_config(&self, value: DbusConfig) -> zbus::Result<()>;

    #[zbus(allow_interactive_auth)]
    async fn set_config_with_keyring(
        &self,
        config: OwnedVariant,
        unlock_gnome_keyring: bool,
    ) -> zbus::Result<()>;

    #[zbus(property)]
    fn pam_internal(&self) -> zbus::Result<Vec<String>>;

    #[zbus(property)]
    fn set_pam_internal(&self, value: Vec<String>) -> zbus::Result<()>;

    async fn add_pam_internal(&self, service: &str) -> zbus::Result<()>;
    async fn remove_pam_internal(&self, service: &str) -> zbus::Result<()>;
    async fn clear_pam_internal(&self) -> zbus::Result<()>;

    async fn get_gdm_face_auth(&self) -> zbus::Result<bool>;
    #[zbus(allow_interactive_auth)]
    async fn set_gdm_face_auth(&self, enabled: bool) -> zbus::Result<bool>;

    #[zbus(signal)]
    fn face_status(&self, status: CaptureStatus) -> zbus::Result<()>;

    #[zbus(signal)]
    fn verify_status(
        &self,
        result: VerifyResult,
        faces: Vec<(String, f64, f64, bool, f64, f64, bool)>,
        rgb_status: CaptureStatus,
        ir_status: CaptureStatus,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    fn verify_diagnostic(&self, message: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    fn preview_frame(&self, jpeg: &[u8]) -> zbus::Result<()>;

    #[zbus(signal)]
    fn enroll_status(
        &self,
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
    use super::*;

    struct TestBus {
        process: std::process::Child,
        address: String,
        _directory: tempfile::TempDir,
    }

    impl TestBus {
        fn new() -> Option<Self> {
            use std::io::BufRead;
            let directory = tempfile::tempdir().unwrap();
            let address = format!("unix:path={}", directory.path().join("bus").display());
            let process = std::process::Command::new("dbus-daemon")
                .args([
                    "--session",
                    "--nofork",
                    "--print-address=1",
                    &format!("--address={address}"),
                ])
                .stdout(std::process::Stdio::piped())
                .spawn();
            let process = match process {
                Ok(process) => process,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    eprintln!("SKIP: private-bus regression needs dbus-daemon");
                    return None;
                }
                Err(error) => panic!("cannot start private bus: {error}"),
            };
            let mut bus = Self {
                process,
                address,
                _directory: directory,
            };
            let mut published = String::new();
            std::io::BufReader::new(bus.process.stdout.take().unwrap())
                .read_line(&mut published)
                .unwrap();
            assert!(!published.trim().is_empty(), "private bus did not start");
            Some(bus)
        }
    }

    impl Drop for TestBus {
        fn drop(&mut self) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }

    #[tokio::test]
    async fn gaze_proxy_rejects_non_root_owners_and_pins_root_owners() {
        let Some(bus) = TestBus::new() else { return };
        let server = zbus::connection::Builder::address(bus.address.as_str())
            .name("com.gundulabs.Gaze")
            .build()
            .await
            .unwrap();
        let client = zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .unwrap();
        let result = trusted_gaze_proxy_on(&client).await;
        if unsafe { libc::geteuid() } == 0 {
            let proxy = result.unwrap();
            assert_eq!(
                proxy.inner().destination().as_str(),
                server.unique_name().unwrap().as_str()
            );
            server.release_name("com.gundulabs.Gaze").await.unwrap();
            client.request_name("com.gundulabs.Gaze").await.unwrap();
            assert_eq!(
                proxy.inner().destination().as_str(),
                server.unique_name().unwrap().as_str()
            );
        } else {
            assert!(result.unwrap_err().to_string().contains("uid 0"));
        }
    }

    #[tokio::test]
    async fn gaze_proxy_fails_closed_without_a_daemon_owner() {
        let Some(bus) = TestBus::new() else { return };
        let client = zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .unwrap();
        assert!(trusted_gaze_proxy_on(&client).await.is_err());
    }

    #[derive(Clone, Copy, PartialEq)]
    enum FakeWrite {
        Accept,
        Refuse,
        Unknown,
    }

    struct FakeDaemon {
        combined_write: FakeWrite,
        toml: Option<String>,
        calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    struct PartialUpdateDaemon(std::sync::Arc<std::sync::Mutex<Config>>);

    #[zbus::interface(name = "com.gundulabs.Gaze")]
    impl PartialUpdateDaemon {
        async fn update_config(&self, changes: Vec<(String, String)>) -> zbus::fdo::Result<()> {
            let mut stored = self.0.lock().unwrap();
            *stored = stored
                .with_changes(&changes)
                .map_err(|e| zbus::fdo::Error::InvalidArgs(e.to_string()))?;
            Ok(())
        }
    }

    #[tokio::test]
    async fn overlapping_writes_from_two_clients_are_both_kept() {
        let Some(bus) = TestBus::new() else { return };
        let base = Config::default();
        let stored = std::sync::Arc::new(std::sync::Mutex::new(base.clone()));
        let (_server, proxy) = fake_daemon(&bus, PartialUpdateDaemon(stored.clone())).await;
        let level = base.with_key("security.level", "high").unwrap();
        let templates = base.with_key("enrollment.max_templates", "7").unwrap();
        for config in [&level, &templates] {
            apply_config_changes_to_daemon(&proxy, &base, config, true)
                .await
                .unwrap();
        }
        let stored = stored.lock().unwrap();
        assert_eq!(stored.security.level, "high");
        assert_eq!(stored.enrollment.max_templates, 7);
    }

    #[tokio::test]
    async fn a_partial_update_falls_back_to_the_whole_config_on_an_older_daemon() {
        let Some(bus) = TestBus::new() else { return };
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let daemon = FakeDaemon {
            combined_write: FakeWrite::Accept,
            toml: None,
            calls: calls.clone(),
        };
        let (_server, proxy) = fake_daemon(&bus, daemon).await;
        let base = Config::default();
        let config = base.with_key("enrollment.max_templates", "7").unwrap();
        apply_config_changes_to_daemon(&proxy, &base, &config, true)
            .await
            .unwrap();
        assert_eq!(*calls.lock().unwrap(), ["combined 0x0"]);
    }

    #[zbus::interface(name = "com.gundulabs.Gaze")]
    impl FakeDaemon {
        async fn set_config_with_ir_frame_size(
            &self,
            _config: OwnedVariant,
            _unlock_gnome_keyring: bool,
            _unlock_kwallet: bool,
            width: u32,
            height: u32,
        ) -> zbus::fdo::Result<()> {
            if self.combined_write == FakeWrite::Unknown {
                return Err(zbus::fdo::Error::UnknownMethod("older daemon".into()));
            }
            self.calls
                .lock()
                .unwrap()
                .push(format!("combined {width}x{height}"));
            if self.combined_write == FakeWrite::Refuse {
                return Err(zbus::fdo::Error::AccessDenied("refused".into()));
            }
            Ok(())
        }

        async fn set_ir_frame_size(&self, width: u32, height: u32) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("size {width}x{height}"));
        }

        async fn set_config_with_wallets(
            &self,
            _config: OwnedVariant,
            _unlock_gnome_keyring: bool,
            _unlock_kwallet: bool,
        ) {
            self.calls.lock().unwrap().push("wallets".into());
        }

        async fn config_toml(&self) -> zbus::fdo::Result<String> {
            self.toml
                .clone()
                .ok_or_else(|| zbus::fdo::Error::UnknownMethod("older daemon".into()))
        }

        #[zbus(property)]
        async fn config(&self) -> DbusConfig {
            let mut config = Config::default();
            config.cameras.rgb = "/dev/video7".into();
            config.into()
        }
    }

    async fn fake_daemon(
        bus: &TestBus,
        daemon: impl zbus::object_server::Interface,
    ) -> (zbus::Connection, GazeProxy<'static>) {
        let server = zbus::connection::Builder::address(bus.address.as_str())
            .serve_at("/com/gundulabs/Gaze", daemon)
            .name("com.gundulabs.Gaze")
            .build()
            .await
            .unwrap();
        let client = zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .unwrap();
        let proxy = GazeProxy::new(&client).await.unwrap();
        (server, proxy)
    }

    #[tokio::test]
    async fn a_settings_write_is_one_request_unless_the_daemon_is_older() {
        for (combined_write, accepted, expected) in [
            (FakeWrite::Accept, true, vec!["combined 340x340"]),
            (FakeWrite::Refuse, false, vec!["combined 340x340"]),
            (FakeWrite::Unknown, true, vec!["size 340x340", "wallets"]),
        ] {
            let Some(bus) = TestBus::new() else { return };
            let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let daemon = FakeDaemon {
                combined_write,
                toml: None,
                calls: calls.clone(),
            };
            let (_server, proxy) = fake_daemon(&bus, daemon).await;
            let mut config = Config::default();
            config.cameras.set_ir_frame_size(Some((340, 340)));
            let result = apply_config_with_keyring_to_daemon(&proxy, &config).await;
            assert_eq!(result.is_ok(), accepted, "{result:?}");
            assert_eq!(*calls.lock().unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn camera_fallbacks_are_read_from_the_daemon() {
        let mut config = Config::default();
        config.cameras.fallback = vec![crate::config::CameraSystem {
            rgb: "usb:045e:0991".into(),
            ir: String::new(),
            ir_frame_width: None,
            ir_frame_height: None,
            emitter_enabled: false,
            ir_source_marker: None,
            ir_source_driver: None,
        }];
        for (toml, systems) in [(Some(config.to_toml().unwrap()), Some(2)), (None, None)] {
            let Some(bus) = TestBus::new() else { return };
            let current = toml.is_some();
            let daemon = FakeDaemon {
                combined_write: FakeWrite::Accept,
                toml,
                calls: Default::default(),
            };
            let (_server, proxy) = fake_daemon(&bus, daemon).await;
            let cameras = load_cameras_from_daemon(&proxy).await.unwrap();
            if let Some(systems) = systems {
                assert_eq!(cameras.systems().len(), systems);
            }
            assert_eq!(cameras.rgb == "/dev/video7".into(), !current);
        }
    }

    #[tokio::test]
    async fn system_bus_address_ignores_caller_environment() {
        if std::env::var_os("GAZE_TEST_SYSTEM_BUS_OVERRIDE").is_some() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), connect_gaze()).await;
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("executed");
        let socket = directory.path().join("untrusted-bus");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        for address in [
            format!("unix:path={}", socket.display()),
            format!("unixexec:path=/usr/bin/touch,argv1={}", marker.display()),
        ] {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "dbus::tests::system_bus_address_ignores_caller_environment",
                ])
                .env("GAZE_TEST_SYSTEM_BUS_OVERRIDE", "1")
                .env("DBUS_SYSTEM_BUS_ADDRESS", address)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
        }
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
            "connected to a caller-controlled bus"
        );
        assert!(!marker.exists(), "caller-controlled unixexec was executed");
    }

    #[test]
    fn a_mis_framed_face_still_counts_as_a_detected_face() {
        for status in [
            CaptureStatus::Clipped,
            CaptureStatus::NotCentered,
            CaptureStatus::TooFar,
            CaptureStatus::TooClose,
            CaptureStatus::Ready,
            CaptureStatus::Usable,
        ] {
            assert!(status.indicates_face(), "{status:?} should indicate a face");
        }
        for status in [
            CaptureStatus::Unused,
            CaptureStatus::NoFace,
            CaptureStatus::TooDark,
        ] {
            assert!(
                !status.indicates_face(),
                "{status:?} should not indicate a face"
            );
        }
    }

    #[test]
    fn only_framing_problems_are_framing_hints() {
        for status in [
            CaptureStatus::Clipped,
            CaptureStatus::NotCentered,
            CaptureStatus::TooFar,
            CaptureStatus::TooClose,
        ] {
            assert!(status.is_framing_hint(), "{status:?} is a framing hint");
        }
        for status in [
            CaptureStatus::Unused,
            CaptureStatus::NoFace,
            CaptureStatus::TooDark,
            CaptureStatus::Ready,
            CaptureStatus::Usable,
        ] {
            assert!(
                !status.is_framing_hint(),
                "{status:?} is not a framing hint"
            );
        }
    }

    #[test]
    fn status_priority_orders_usable_above_ready_above_framing() {
        assert!(CaptureStatus::Usable.priority() > CaptureStatus::Ready.priority());
        assert!(CaptureStatus::Ready.priority() > CaptureStatus::Clipped.priority());
        assert!(CaptureStatus::Clipped.priority() > CaptureStatus::TooDark.priority());
        assert!(CaptureStatus::TooDark.priority() > CaptureStatus::NoFace.priority());
        assert!(CaptureStatus::NoFace.priority() > CaptureStatus::Unused.priority());
        assert_eq!(
            CaptureStatus::NotCentered.priority(),
            CaptureStatus::TooFar.priority()
        );
        assert_eq!(
            CaptureStatus::TooFar.priority(),
            CaptureStatus::TooClose.priority()
        );
        assert_eq!(
            CaptureStatus::TooClose.priority(),
            CaptureStatus::Clipped.priority()
        );
    }

    #[derive(Clone, Debug, Serialize, Deserialize, Variant, OwnedVariant, Type)]
    struct OldBenchmarkResult {
        component: String,
        mean_ms: f64,
        p95_ms: f64,
        min_ms: f64,
        fps: f64,
    }

    fn benchmark_method_return<B>(body: &B) -> zbus::message::Message
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        zbus::message::Message::method_call("/com/gundulabs/Gaze", "Benchmark")
            .interface("com.gundulabs.Gaze")
            .build(body)
            .expect("a valid message")
    }

    fn benchmark_result(requested_device: &str, fallback_reason: &str) -> BenchmarkResult {
        BenchmarkResult {
            component: "Face detector".to_string(),
            execution_provider: "cpu".to_string(),
            device: "cpu".to_string(),
            requested_execution_provider: "cpu".to_string(),
            requested_device: requested_device.to_string(),
            fallback_reason: fallback_reason.to_string(),
            mean_ms: 1.0,
            p95_ms: 2.0,
            min_ms: 0.5,
            fps: 1000.0,
        }
    }

    #[test]
    fn current_benchmark_layout_decodes() {
        let reply = benchmark_method_return(&vec![benchmark_result("cpu", "")]);
        let decoded = benchmark_from_reply(&reply.body())
            .expect("no error")
            .expect("current layout is readable");

        assert_eq!(decoded.len(), 1);
        assert!(decoded[0].ran_as_configured());
    }

    #[test]
    fn older_daemon_benchmark_layout_is_reported_not_decoded() {
        let old = vec![OldBenchmarkResult {
            component: "Face detector".to_string(),
            mean_ms: 1.0,
            p95_ms: 2.0,
            min_ms: 0.5,
            fps: 1000.0,
        }];
        let reply = benchmark_method_return(&old);

        assert!(
            benchmark_from_reply(&reply.body())
                .expect("a layout mismatch is not an error")
                .is_none()
        );
    }

    #[test]
    fn a_benchmark_reply_body_is_not_a_variant() {
        let reply = benchmark_method_return(&vec![benchmark_result("cpu", "")]);
        let body = reply.body();

        assert_eq!(body.signature(), <Vec<BenchmarkResult> as Type>::SIGNATURE);
        assert!(
            body.deserialize::<OwnedVariant>().is_err(),
            "a method reply body is the value itself, so reading it as a variant must fail"
        );
    }

    #[test]
    fn a_device_fallback_is_not_reported_as_configured() {
        assert!(!benchmark_result("npu", "no npu driver").ran_as_configured());
        assert!(!benchmark_result("npu", "").ran_as_configured());
    }

    #[test]
    fn auto_benchmark_accepts_either_npu_vendor_but_not_cpu_fallback() {
        for provider in ["openvino", "vitis"] {
            let mut result = benchmark_result("npu", "");
            result.execution_provider = provider.into();
            result.device = "npu".into();
            result.requested_execution_provider = "auto".into();
            result.requested_device = "npu".into();
            assert!(result.ran_as_configured());
            result.execution_provider = "cpu".into();
            result.device = "cpu".into();
            assert!(!result.ran_as_configured());
        }
    }

    #[test]
    fn enum_display_strings_are_user_facing_messages() {
        assert_eq!(
            CaptureStatus::NoFace.to_string(),
            "Please look at the camera..."
        );
        assert_eq!(CaptureStatus::TooDark.to_string(), "Need more light...");
        assert_eq!(CaptureStatus::Ready.to_string(), "Hold still...");
        assert_eq!(CaptureStatus::Usable.to_string(), "Hold still...");
        assert_eq!(
            EnrollPrompt::LookLeft.to_string(),
            "Turn your face slightly left"
        );
        assert_eq!(VerifyResult::VerifyNoMatch.as_ref(), "VerifyNoMatch");
    }

    #[derive(Clone, Debug, Variant, OwnedVariant, Type)]
    struct OldStorage {
        encrypt_templates: bool,
    }

    #[derive(Clone, Debug, Variant, OwnedVariant, Type)]
    struct OldConfig {
        security: DbusSecurityLevel,
        cameras: DbusCameraConfig,
        auth: DbusAuthConfig,
        enrollment: DbusEnrollmentConfig,
        liveness: DbusLivenessConfig,
        storage: OldStorage,
    }

    fn old_daemon_property() -> OwnedVariant {
        let old = OldConfig {
            security: SecurityLevel::default().into(),
            cameras: CameraConfig::default().into(),
            auth: AuthConfig::default().into(),
            enrollment: EnrollmentConfig::default().into(),
            liveness: LivenessConfig::default().into(),
            storage: OldStorage {
                encrypt_templates: false,
            },
        };
        OwnedVariant::try_from(Variant::from(old)).expect("old config converts to a value")
    }

    #[test]
    fn keyring_and_its_prerequisites_can_be_disabled_in_one_update() {
        for disable_liveness in [true, false] {
            let mut config = Config::default();
            config.storage.encrypt_templates = true;
            config.storage.unlock_gnome_keyring = true;
            config.liveness.enabled = true;
            if disable_liveness {
                config.liveness.enabled = false;
            } else {
                config.storage.encrypt_templates = false;
            }
            config.storage.unlock_gnome_keyring = false;

            let wire = DbusConfig::from(config);
            let raw = OwnedVariant::try_from(Variant::from(wire)).unwrap();
            // A keyring-aware client sees the flag, so an inconsistent update is a real error.
            assert!(config_update_from_property(raw.try_clone().unwrap(), true).is_err());
            let updated = config_update_from_property(raw, false).unwrap();
            assert!(!updated.storage.unlock_gnome_keyring);
            assert_eq!(updated.liveness.enabled, !disable_liveness);
            assert_eq!(updated.storage.encrypt_templates, disable_liveness);
        }
    }

    #[test]
    fn enabling_keyring_in_a_config_update_requires_both_prerequisites() {
        for liveness in [false, true] {
            for encryption in [false, true] {
                let mut config = Config::default();
                config.liveness.enabled = liveness;
                config.storage.encrypt_templates = encryption;
                let raw = OwnedVariant::try_from(DbusConfig::from(config)).unwrap();
                let updated = config_update_from_property(raw, true);
                assert_eq!(updated.is_ok(), liveness && encryption);
                if let Ok(updated) = updated {
                    assert!(updated.storage.unlock_gnome_keyring);
                }
            }
        }
    }

    #[test]
    fn the_ir_frame_size_stays_off_the_legacy_config_wire() {
        let mut config = Config::default();
        config.cameras.set_ir_frame_size(Some((340, 340)));
        let raw = OwnedVariant::try_from(DbusConfig::from(config)).unwrap();
        let decoded = config_from_property(raw)
            .expect("no error")
            .expect("current layout is readable");
        assert_eq!(decoded.cameras.ir_frame_size(), None);
    }

    #[test]
    fn rgb_fallback_lists_round_trip_without_changing_the_config_wire_signature() {
        for rgb in [
            CameraSources::from("primary"),
            CameraSources::Ordered(vec!["usb:046d:081b".into(), "primary".into()]),
            CameraSources::Ordered(vec!["source with \"quotes\" and \\slashes".into()]),
            CameraSources::Ordered(vec![]),
        ] {
            let mut config = Config::default();
            config.cameras.rgb = rgb.clone();
            let wire = DbusConfig::from(config);
            let raw = OwnedVariant::try_from(Variant::from(wire)).unwrap();
            assert_eq!(raw.value_signature(), DbusConfig::SIGNATURE);
            let decoded: Config = DbusConfig::try_from(raw).unwrap().into();
            assert_eq!(decoded.cameras.rgb, rgb);
        }
    }

    #[test]
    fn file_only_settings_survive_the_config_toml_reply() {
        let mut config = Config::default();
        config.liveness.ir_model = true;
        config.liveness.ir_threshold = 0.6;
        config.auth.require_attention = true;
        config.auth.prewarm_ir_on_resume = true;
        config.auth.ssh_trusted_hosts = vec!["192.0.2.10".to_string()];
        config.cameras.auto_rotate = false;
        config.cameras.allow_nonphysical_rgb = true;
        config.cameras.ir_source_marker = Some("/run/ir-bridge".to_string());
        config.cameras.fallback = vec![crate::config::CameraSystem {
            rgb: "usb:045e:0991".into(),
            ir: "/dev/video6".to_string(),
            ir_frame_width: None,
            ir_frame_height: None,
            emitter_enabled: true,
            ir_source_marker: None,
            ir_source_driver: None,
        }];
        config.duress.enabled = true;
        config.storage.unlock_kwallet = true;
        config.cameras.set_ir_frame_size(Some((340, 340)));

        let legacy =
            config_from_property(OwnedVariant::try_from(DbusConfig::from(config.clone())).unwrap())
                .unwrap()
                .unwrap();
        assert!(!legacy.liveness.ir_model);

        let decoded = config_from_toml(&config.to_toml().unwrap()).unwrap();
        assert!(decoded.liveness.ir_model);
        assert_eq!(decoded.liveness.ir_threshold, 0.6);
        assert!(decoded.auth.require_attention);
        assert!(decoded.auth.prewarm_ir_on_resume);
        assert_eq!(decoded.auth.ssh_trusted_hosts, ["192.0.2.10"]);
        assert!(!decoded.cameras.auto_rotate);
        assert!(decoded.cameras.allow_nonphysical_rgb);
        assert_eq!(
            decoded.cameras.ir_source_marker.as_deref(),
            Some("/run/ir-bridge")
        );
        assert_eq!(decoded.cameras.fallback, config.cameras.fallback);
        assert!(decoded.duress.enabled);
        assert!(decoded.storage.unlock_kwallet);
        assert_eq!(decoded.cameras.ir_frame_size(), Some((340, 340)));
    }

    #[test]
    fn auto_rotate_stays_off_the_legacy_config_wire() {
        let mut config = Config::default();
        config.cameras.auto_rotate = false;
        let raw = OwnedVariant::try_from(DbusConfig::from(config)).unwrap();
        let decoded = config_from_property(raw)
            .expect("no error")
            .expect("current layout is readable");
        assert!(decoded.cameras.auto_rotate);
    }

    #[test]
    fn allow_nonphysical_rgb_stays_off_the_legacy_config_wire() {
        let mut config = Config::default();
        config.cameras.allow_nonphysical_rgb = true;
        config.cameras.allow_untrusted_rgb_writers = true;
        let raw = OwnedVariant::try_from(DbusConfig::from(config)).unwrap();
        assert_eq!(raw.value_signature(), DbusConfig::SIGNATURE);
        let decoded = config_from_property(raw)
            .expect("no error")
            .expect("current layout is readable");
        assert!(!decoded.cameras.allow_nonphysical_rgb);
        assert!(!decoded.cameras.allow_untrusted_rgb_writers);
    }

    #[test]
    fn current_layout_decodes() {
        let raw =
            OwnedVariant::try_from(Variant::from(DbusConfig::from(Config::default()))).unwrap();
        let decoded = config_from_property(raw)
            .expect("no error")
            .expect("current layout is readable");
        assert_eq!(decoded.auth.start_delay_scope(), "screen_lock");
    }

    #[test]
    fn older_daemon_layout_is_reported_not_decoded() {
        assert!(
            config_from_property(old_daemon_property())
                .expect("a layout mismatch is not an error")
                .is_none()
        );
    }

    #[test]
    fn decoding_an_older_layout_directly_would_panic() {
        let raw = old_daemon_property();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            DbusConfig::try_from(raw).is_ok()
        }));
        std::panic::set_hook(previous);
        assert!(
            !matches!(attempt, Ok(true)),
            "expected the raw conversion to fail loudly on a short structure"
        );
    }

    #[test]
    fn serde_plain_uses_kebab_case_wire_values() {
        assert_eq!(
            serde_plain::to_string(&CaptureStatus::TooClose).unwrap(),
            "too-close"
        );
        assert_eq!(
            serde_plain::to_string(&CaptureStatus::TooDark).unwrap(),
            "too-dark"
        );
        assert_eq!(
            serde_plain::to_string(&CaptureStatus::Ready).unwrap(),
            "ready"
        );
        assert_eq!(
            serde_plain::to_string(&CaptureStatus::Usable).unwrap(),
            "usable"
        );
        assert_eq!(
            serde_plain::to_string(&EnrollPrompt::LookStraight).unwrap(),
            "look-straight"
        );
        assert_eq!(
            serde_plain::to_string(&VerifyResult::VerifyMatch).unwrap(),
            "verify-match"
        );

        assert_eq!(
            serde_plain::from_str::<CaptureStatus>("not-centered").unwrap(),
            CaptureStatus::NotCentered
        );
        assert_eq!(
            serde_plain::from_str::<EnrollPrompt>("db-failed").unwrap(),
            EnrollPrompt::DbFailed
        );
        assert_eq!(
            serde_plain::from_str::<VerifyResult>("verify-no-match").unwrap(),
            VerifyResult::VerifyNoMatch
        );
    }

    #[test]
    fn dbus_error_helpers_parse_display_text() {
        let err = zbus::Error::Failure("org.example.Error: useful detail".to_string());
        assert_eq!(dbus_error_message(&err), "useful detail");
        assert!(!dbus_is_file_not_found(&err));

        let err = zbus::Error::Failure("FileNotFound: missing face".to_string());
        assert_eq!(dbus_error_message(&err), "missing face");
        assert!(dbus_is_file_not_found(&err));

        let err = zbus::Error::Failure("plain failure".to_string());
        assert_eq!(dbus_error_message(&err), "plain failure");

        let err = zbus::Error::Failure(
            "org.freedesktop.DBus.Error.ServiceUnknown: service is not activatable".to_string(),
        );
        assert!(dbus_is_not_activatable(&err));

        let err = zbus::Error::Failure("ServiceUnknown".to_string());
        assert!(dbus_is_not_activatable(&err));

        let err = zbus::Error::Failure("org.freedesktop.DBus.Error.UnknownMethod".to_string());
        assert!(dbus_is_unknown_method(&err));

        let err = zbus::Error::Failure("camera unavailable".to_string());
        assert!(!dbus_is_not_activatable(&err));
        assert!(!dbus_is_unknown_method(&err));
    }

    #[test]
    fn daemon_state_treats_a_restart_loop_as_failed() {
        use DaemonState::*;
        let state = DaemonState::from_unit;
        assert_eq!(state("loaded", "activating", "start", "enabled"), Starting);
        assert_eq!(state("loaded", "active", "running", "enabled"), Starting);
        assert_eq!(
            state("loaded", "activating", "auto-restart", "enabled"),
            Failed
        );
        assert_eq!(state("loaded", "failed", "failed", "enabled"), Failed);
        assert_eq!(state("loaded", "inactive", "dead", "disabled"), Disabled);
        assert_eq!(state("masked", "inactive", "dead", "masked"), Disabled);
        assert_eq!(state("loaded", "inactive", "dead", "enabled"), Stopped);
        assert_eq!(state("not-found", "inactive", "dead", ""), NotInstalled);
    }
}
