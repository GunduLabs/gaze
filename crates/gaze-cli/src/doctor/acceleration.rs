// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use gaze_core::acceleration::{NpuDevice, discover_npus, first_provider, provider_runtime};
use std::path::Path;

fn register_fix(library: &Path) -> String {
    format!(
        "Link the vendor's libonnxruntime.so to {} and list its SDK library directories in {}; then restart gazed.",
        library.display(),
        library.with_file_name("library-path").display()
    )
}

// OpenVINO can also drive an Intel GPU or CPU, so only NPU devices need /sys/class/accel.
fn active_provider<'a>(config: Option<&'a Config>, devices: &[NpuDevice]) -> Option<&'a str> {
    let inference = &config?.inference;
    match inference.execution_provider.as_str() {
        "cpu" => None,
        "auto" => first_provider(devices),
        provider => Some(provider),
    }
}

pub(super) fn check_acceleration(report: &mut Report, config: Option<&Config>) {
    check_devices(report, config, &discover_npus());
}

fn check_devices(report: &mut Report, config: Option<&Config>, devices: &[NpuDevice]) {
    let wants_npu = config.is_some_and(|config| {
        config.inference.execution_provider != "cpu" && config.inference.device == "npu"
    });
    if devices.is_empty() && wants_npu {
        report.warning(
            "NPU hardware",
            "no supported NPU driver is bound in /sys/class/accel",
            "Install your vendor's NPU kernel driver and firmware; an Intel or AMD CPU alone does not imply an NPU.",
        );
    }
    for device in devices {
        let Some(provider) = device.provider else {
            let detail = format!(
                "{} is an AMD XDNA 1 NPU (Phoenix/Hawk Point), which Gaze does not support",
                device.node.display()
            );
            if wants_npu && first_provider(devices).is_none() {
                report.warning(
                    "NPU hardware",
                    detail,
                    "Choose cpu/cpu in `gaze config`, then restart gazed.",
                );
            } else {
                report.off(
                    "NPU hardware",
                    detail,
                    "Nothing to set up; Gaze does not need an NPU.",
                );
            }
            continue;
        };
        report.pass(
            "NPU hardware",
            format!(
                "{} uses {} ({})",
                device.node.display(),
                device.driver,
                provider
            ),
        );
        if !device.node.exists() {
            report.warning(
                "NPU device",
                format!("{} is missing", device.node.display()),
                "Check the NPU kernel driver, firmware, and /dev/accel permissions.",
            );
        }
    }

    let Some(config) = config else {
        return;
    };
    if let Some(provider) = active_provider(Some(config), devices) {
        if provider == "vitis" && !devices.is_empty() && first_provider(devices).is_none() {
            return;
        }
        let library = provider_runtime(provider);
        if library.is_file() {
            report.pass(
                "Accelerator runtime",
                format!(
                    "{} is registered; `gaze doctor --benchmark` checks model sessions",
                    library.display()
                ),
            );
        } else {
            report.warning(
                "Accelerator runtime",
                format!("{provider} is configured but not registered"),
                register_fix(&library),
            );
        }
        return;
    }

    let mut providers: Vec<&str> = devices
        .iter()
        .filter_map(|device| device.provider)
        .collect();
    providers.sort_unstable();
    providers.dedup();
    for provider in providers {
        let library = provider_runtime(provider);
        if library.is_file() {
            report.off(
                "NPU acceleration",
                format!("{provider} runtime is registered; CPU is configured"),
                "Choose auto/npu in `gaze config`, then restart gazed.",
            );
        } else {
            report.off(
                "NPU acceleration",
                format!("an NPU is present but no {provider} runtime is registered"),
                format!(
                    "{} Then choose auto/npu in `gaze config`.",
                    register_fix(&library)
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gaze_core::config::Config;
    use std::path::PathBuf;

    fn config_with_provider(provider: &str) -> Config {
        let mut config = Config::default();
        config.inference.execution_provider = provider.to_string();
        config
    }

    fn device(provider: &'static str) -> NpuDevice {
        NpuDevice {
            node: PathBuf::from("/dev/accel/accel0"),
            driver: "intel_vpu".to_string(),
            provider: Some(provider),
        }
    }

    fn xdna1() -> NpuDevice {
        NpuDevice {
            driver: "amdxdna".to_string(),
            provider: None,
            ..device("vitis")
        }
    }

    #[test]
    fn cpu_never_selects_a_provider_even_with_npus_present() {
        let config = config_with_provider("cpu");
        let devices = vec![device("openvino")];
        assert_eq!(active_provider(Some(&config), &devices), None);
    }

    #[test]
    fn auto_selects_the_first_discovered_npu() {
        let config = config_with_provider("auto");
        let devices = vec![device("openvino"), device("vitis")];
        assert_eq!(active_provider(Some(&config), &devices), Some("openvino"));
    }

    #[test]
    fn auto_skips_an_unsupported_npu() {
        let config = config_with_provider("auto");
        assert_eq!(active_provider(Some(&config), &[xdna1()]), None);
        let devices = vec![xdna1(), device("openvino")];
        assert_eq!(active_provider(Some(&config), &devices), Some("openvino"));
    }

    #[test]
    fn unsupported_npu_never_suggests_registering_a_runtime() {
        for (provider, inference_device, level) in [
            ("cpu", "cpu", Level::Off),
            ("auto", "npu", Level::Warning),
            ("vitis", "npu", Level::Warning),
        ] {
            let mut config = config_with_provider(provider);
            config.inference.device = inference_device.to_string();
            let mut report = Report::default();
            check_devices(&mut report, Some(&config), &[xdna1()]);
            assert_eq!(report.checks.len(), 1, "{provider}");
            assert_eq!(report.count(level), 1, "{provider}");
            assert!(report.checks[0].message.contains("XDNA 1"), "{provider}");
        }
    }

    #[test]
    fn auto_with_no_npu_selects_nothing() {
        let config = config_with_provider("auto");
        assert_eq!(active_provider(Some(&config), &[]), None);
    }

    #[test]
    fn explicit_provider_is_used_verbatim() {
        let config = config_with_provider("openvino");
        assert_eq!(active_provider(Some(&config), &[]), Some("openvino"));
        let config = config_with_provider("vitis");
        let devices = vec![device("openvino")];
        assert_eq!(active_provider(Some(&config), &devices), Some("vitis"));
    }

    #[test]
    fn missing_config_selects_nothing() {
        let devices = vec![device("openvino")];
        assert_eq!(active_provider(None, &devices), None);
    }

    #[test]
    fn register_fix_names_the_library_and_its_config_file() {
        let library = Path::new("/usr/lib/gaze/runtimes/openvino/libonnxruntime.so");
        let fix = register_fix(library);
        assert!(
            fix.contains("/usr/lib/gaze/runtimes/openvino/libonnxruntime.so"),
            "{fix}"
        );
        assert!(
            fix.contains("/usr/lib/gaze/runtimes/openvino/library-path"),
            "{fix}"
        );
        assert!(fix.contains("restart gazed"), "{fix}");
    }
}
