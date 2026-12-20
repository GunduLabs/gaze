// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

pub(super) fn detected_source_remedy(
    cameras: &[(String, String)],
    key: &str,
    automatic: Option<&str>,
) -> String {
    let detected: Vec<&str> = cameras
        .iter()
        .filter(|(_, target)| target != gaze_core::config::DEFAULT_RGB_CAMERA)
        .map(|(_, target)| target.as_str())
        .collect();

    if detected.is_empty() {
        return match automatic {
            Some(automatic) => format!(
                "No PipeWire source is currently advertised. Reconnect the camera, then set \
                 {key} to a detected source, or to \"{automatic}\" to resolve it at runtime."
            ),
            None => format!(
                "No PipeWire source is currently advertised. Reconnect the camera, then set \
                 {key} to a detected source."
            ),
        };
    }

    format!(
        "Run `gaze config` to pick one interactively, or set {key} to one of the detected \
         sources: {}",
        detected
            .iter()
            .map(|target| format!("\"{target}\""))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

pub(super) fn gstreamer_package_hint_for(os_release: &str) -> &'static str {
    match os_family(os_release) {
        Some(OsFamily::Arch) => {
            "Install them with `sudo pacman -S gst-plugins-base gst-plugins-good gst-plugin-pipewire`."
        }
        Some(OsFamily::Debian) => {
            "Install them with `sudo apt install gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-pipewire`."
        }
        Some(OsFamily::Fedora) => {
            "Install them with `sudo dnf install gstreamer1-plugins-base gstreamer1-plugins-good pipewire-gstreamer`."
        }
        Some(OsFamily::Suse) => {
            "Install them with `sudo zypper install gstreamer-plugins-base gstreamer-plugins-good gstreamer-plugin-pipewire`."
        }
        None => {
            "Install the GStreamer base, good, and PipeWire plugin packages for this distribution."
        }
    }
}

pub(super) fn gstreamer_package_hint() -> &'static str {
    let os_release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    gstreamer_package_hint_for(&os_release)
}

pub(super) fn check_gstreamer_plugins(report: &mut Report) -> bool {
    match gaze_vision::camera::missing_camera_elements() {
        Ok(missing) if missing.is_empty() => {
            report.pass(
                "GStreamer plugins",
                "base, JPEG/V4L2, and PipeWire camera elements are available",
            );
            true
        }
        Ok(missing) => {
            report.error(
                "GStreamer plugins",
                format!(
                    "required camera elements are missing: {}",
                    missing.join(", ")
                ),
                gstreamer_package_hint(),
            );
            false
        }
        Err(err) => {
            report.error(
                "GStreamer plugins",
                format!("the plugin registry could not be initialized: {err}"),
                gstreamer_package_hint(),
            );
            false
        }
    }
}

pub(super) fn check_cameras(report: &mut Report, config: Option<&Config>, config_from_file: bool) {
    if !check_gstreamer_plugins(report) {
        return;
    }

    let Some(config) = config else {
        return;
    };

    for (system, (rgb_name, ir_name)) in config.cameras.systems().iter().zip(CAMERA_CHECK_NAMES) {
        check_camera_system(report, system, rgb_name, ir_name, config_from_file);
    }
}

const CAMERA_CHECK_NAMES: [(&str, &str); 1 + gaze_core::config::MAX_CAMERA_FALLBACKS] = [
    ("RGB camera", "IR camera"),
    ("Fallback 1 RGB camera", "Fallback 1 IR camera"),
    ("Fallback 2 RGB camera", "Fallback 2 IR camera"),
    ("Fallback 3 RGB camera", "Fallback 3 IR camera"),
];

fn check_camera_system(
    report: &mut Report,
    system: &gaze_core::config::CameraConfig,
    rgb_name: &'static str,
    ir_name: &'static str,
    config_from_file: bool,
) {
    let rgb = system.rgb.first();
    if matches!(system.rgb, gaze_core::config::CameraSources::Ordered(_)) && !rgb.is_empty() {
        report.pass(
            rgb_name,
            format!(
                "ordered sources {} will be tried at runtime; unavailable sources are skipped",
                system.rgb
            ),
        );
    } else if !rgb.is_empty() {
        match gaze_vision::camera::enumerate_cameras() {
            Ok(cameras) => {
                let detected = cameras
                    .iter()
                    .filter(|(_, target)| target != gaze_core::config::DEFAULT_RGB_CAMERA)
                    .count();
                if rgb == gaze_core::config::DEFAULT_RGB_CAMERA {
                    if detected > 0 {
                        report.pass(
                            rgb_name,
                            format!("{detected} color camera(s) visible through PipeWire"),
                        );
                    } else {
                        report.warning(
                            rgb_name,
                            "no physical color camera was advertised by PipeWire",
                            "Check camera privacy controls and run `gaze config` from the local desktop session.",
                        );
                    }
                } else if rgb.starts_with("pipewiresrc target-object=") {
                    if cameras.iter().any(|(_, target)| target == rgb) {
                        report.pass(rgb_name, "the configured PipeWire source is visible");
                    } else {
                        report.error(
                            rgb_name,
                            format!("configured source is not visible: {rgb}"),
                            detected_source_remedy(
                                &cameras,
                                "cameras.rgb",
                                Some(gaze_core::config::DEFAULT_RGB_CAMERA),
                            ),
                        );
                    }
                } else if gaze_vision::camera::parse_usb_spec(rgb).is_some() {
                    check_usb_camera(report, rgb_name, "cameras.rgb", rgb, true);
                } else if let Some(name) = gaze_vision::camera::parse_libcamera_spec(rgb) {
                    check_libcamera_camera(report, rgb_name, "cameras.rgb", name);
                } else if rgb.starts_with("/dev/video") {
                    match fs::metadata(rgb) {
                        Ok(metadata) if metadata.file_type().is_char_device() => {
                            report.pass(rgb_name, format!("{rgb} is a character device"));
                        }
                        Ok(_) => report.error(
                            rgb_name,
                            format!("{rgb} is not a character device"),
                            "Point cameras.rgb at a /dev/video* node.",
                        ),
                        Err(err) => report.error(
                            rgb_name,
                            format!("{rgb} is not accessible: {err}"),
                            "Check the device path and permissions.",
                        ),
                    }
                } else {
                    report.warning(
                        rgb_name,
                        "a custom GStreamer source is configured and was not opened by this read-only check",
                        "Run `gaze test` to verify that the custom source produces frames.",
                    );
                }
            }
            Err(err) => report.error(
                rgb_name,
                format!("GStreamer camera enumeration failed: {err}"),
                "Verify the GStreamer PipeWire plugin is installed and PipeWire is running.",
            ),
        }
    }

    let ir = system.ir.trim();
    if ir.is_empty() {
        return;
    }
    if ir.starts_with("/dev/video") {
        match fs::metadata(ir) {
            Ok(metadata) if metadata.file_type().is_char_device() => {
                check_ir_node(report, ir_name, system, ir, config_from_file);
            }
            Ok(_) => report.error(
                ir_name,
                format!("{ir} is not a device node"),
                "Choose the IR camera's /dev/video* node.",
            ),
            Err(err) => report.error(
                ir_name,
                format!("cannot access {ir}: {err}"),
                "Correct cameras.ir or reconnect the IR camera.",
            ),
        }
    } else if ir.starts_with("pipewiresrc target-object=") {
        match gaze_vision::camera::enumerate_ir_cameras() {
            Ok(cameras) => {
                let misrouted = gaze_vision::camera::resolve_node_for(ir, false).and_then(|node| {
                    gaze_vision::camera::misrouted_ir_node(&node).map(|found| (node, found))
                });
                if let Some((node, found)) = misrouted {
                    report_misrouted_ir(report, ir_name, &node, &found);
                } else if cameras.iter().any(|(_, target)| target == ir) {
                    report.pass(ir_name, "the configured PipeWire source is visible");
                } else {
                    report.error(
                        ir_name,
                        format!("configured source is not visible: {ir}"),
                        detected_source_remedy(&cameras, "cameras.ir", None),
                    );
                }
            }
            Err(err) => report.error(
                ir_name,
                format!("GStreamer IR camera enumeration failed: {err}"),
                "Verify PipeWire is running and the IR device is connected.",
            ),
        }
    } else if gaze_vision::camera::parse_usb_spec(ir).is_some() {
        check_usb_camera(report, ir_name, "cameras.ir", ir, false);
    } else if let Some(name) = gaze_vision::camera::parse_libcamera_spec(ir) {
        check_libcamera_camera(report, ir_name, "cameras.ir", name);
    } else {
        report.warning(
            ir_name,
            "a custom GStreamer source is configured and was not opened by this read-only check",
            "Run `gaze test` to verify that the IR source produces frames.",
        );
    }

    if system.emitter_enabled {
        check_i2c_emitter(report, ir);
    }
}

fn report_misrouted_ir(
    report: &mut Report,
    ir_name: &'static str,
    node: &str,
    found: &gaze_vision::camera::MisroutedIrNode,
) {
    let greyscale = &found.greyscale_node;
    report.warning(
        ir_name,
        format!(
            "{node} delivers {} but no greyscale format, while {greyscale} on the same camera \
             does, so cameras.ir probably points at the color camera",
            found.formats.join(", ")
        ),
        format!(
            "Set cameras.ir to \"{greyscale}\" (or pick its PipeWire source in `gaze config`), \
             restart gazed, then re-enroll, since IR templates captured through {node} came \
             from the color camera."
        ),
    );
}

fn check_ir_node(
    report: &mut Report,
    ir_name: &'static str,
    cameras: &gaze_core::config::CameraConfig,
    node: &str,
    config_from_file: bool,
) {
    if gaze_vision::camera::is_physical_node(node) {
        match gaze_vision::camera::misrouted_ir_node(node) {
            Some(found) => report_misrouted_ir(report, ir_name, node, &found),
            None => report.pass(ir_name, format!("{node} is a character device")),
        }
        return;
    }
    if !config_from_file {
        // The daemon's D-Bus config cannot carry the file-only provenance keys, so their
        // absence proves nothing when the config file itself was unreadable.
        report.warning(
            ir_name,
            format!("{node} is virtual and its bridge provenance cannot be verified"),
            "The configuration file was not checked (see the Configuration check above), so \
             cameras.ir_source_marker could not be verified.",
        );
        return;
    }
    if let Err(err) = cameras.validate_ir_bridge_source() {
        report.error(
            ir_name,
            format!("{node} is virtual and its bridge provenance is invalid: {err:#}"),
            "Fix cameras.ir_source_marker and cameras.ir_source_driver in the configuration file.",
        );
        return;
    }
    let Some(bridge) = cameras.ir_bridge_source() else {
        report.error(
            ir_name,
            format!("{node} is a virtual camera, which authentication refuses to open"),
            "If a privileged userspace bridge feeds this node, set cameras.ir_source_marker to \
             the root-owned marker file naming its physical /dev/video* source (optionally \
             pinning it with cameras.ir_source_driver), or point cameras.ir at the physical \
             node.",
        );
        return;
    };
    if let Err(err) = fs::File::open(bridge.marker)
        && err.kind() == std::io::ErrorKind::PermissionDenied
    {
        // A root-owned 0600 marker satisfies the trust rules but cannot be
        // verified by an unprivileged doctor.
        report.warning(
            ir_name,
            format!(
                "bridge marker {} is not readable by this user",
                bridge.marker
            ),
            "Run `sudo gaze doctor` to verify the bridge provenance.",
        );
        return;
    }
    match gaze_vision::camera::check_bridge_marker(node, &bridge) {
        Ok(_) if gaze_vision::camera::node_grants_untrusted_write(node) => report.error(
            ir_name,
            format!("{node} can be written by unprivileged users, so authentication refuses it"),
            "Recorded footage could be replayed into the bridge node. Restrict its \
             permissions (drop the uaccess tag, root:video 0660).",
        ),
        Ok(source) => report.pass(
            ir_name,
            format!(
                "bridge marker {} vouches for physical source {source}",
                bridge.marker
            ),
        ),
        Err(err) => report.error(
            ir_name,
            format!("bridge provenance for {node} failed: {err:#}"),
            "Make sure the bridge service is running and wrote the configured marker.",
        ),
    }
}

fn check_usb_camera(
    report: &mut Report,
    check: &'static str,
    key: &str,
    source: &str,
    want_color: bool,
) {
    let kind = if want_color { "color" } else { "IR" };
    if let Some(node) = gaze_vision::camera::resolve_node_for(source, want_color) {
        report.pass(
            check,
            format!("{source} resolves to the {kind} node {node}"),
        );
    } else if gaze_vision::camera::camera_disconnected(source, want_color, false) {
        report.error(
            check,
            format!("{source} is not connected"),
            format!("Reconnect the camera or correct {key}."),
        );
    } else if running_as_root() {
        report.error(
            check,
            format!("{source} is connected but has no usable {kind} node"),
            format!("Compare with `v4l2-ctl --list-devices`, then correct {key}."),
        );
    } else {
        report.warning(
            check,
            format!("{source} is connected, but its {kind} node could not be read"),
            "Run `sudo gaze doctor` to check the camera.",
        );
    }
}

fn check_libcamera_camera(report: &mut Report, check: &'static str, key: &str, name: &str) {
    if gaze_vision::camera::libcamera_camera_names()
        .iter()
        .any(|camera| camera == name)
    {
        report.pass(check, format!("libcamera lists {name}"));
    } else {
        report.error(
            check,
            format!("libcamera does not list a camera named {name:?}"),
            format!(
                "Close other programs using the camera, install the libcamera GStreamer plugin, \
                 or set {key} to a name from `cam --list`."
            ),
        );
    }
}

pub(super) fn check_i2c_emitter(report: &mut Report, ir: &str) {
    let Some(node) = gaze_vision::camera::resolve_node(ir) else {
        return;
    };
    match gaze_core::ir::i2c::I2cEmitter::diagnose(&node) {
        None => {}
        Some(Ok(emitter)) => report.pass(
            "IR emitter",
            format!("{} matches {node} on {}", emitter.name(), emitter.bus()),
        ),
        Some(Err(reason)) => report.warning(
            "IR emitter",
            format!("the I2C emitter profile for {node} does not apply: {reason}"),
            "Load the i2c-dev module, make sure the IR bridge is running, and check that the \
             sensor driver is bound. Authentication continues without illumination until then.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gstreamer_plugin_remedies_use_distro_package_names() {
        for (os_release, packages) in [
            (
                "ID=omarchy\nID_LIKE=arch\n",
                [
                    "gst-plugins-base",
                    "gst-plugins-good",
                    "gst-plugin-pipewire",
                ],
            ),
            (
                "ID=ubuntu\nID_LIKE=debian\n",
                [
                    "gstreamer1.0-plugins-base",
                    "gstreamer1.0-plugins-good",
                    "gstreamer1.0-pipewire",
                ],
            ),
            (
                "ID=fedora\n",
                [
                    "gstreamer1-plugins-base",
                    "gstreamer1-plugins-good",
                    "pipewire-gstreamer",
                ],
            ),
            (
                "ID=opensuse-tumbleweed\nID_LIKE=suse\n",
                [
                    "gstreamer-plugins-base",
                    "gstreamer-plugins-good",
                    "gstreamer-plugin-pipewire",
                ],
            ),
        ] {
            let hint = gstreamer_package_hint_for(os_release);
            for package in packages {
                assert!(hint.contains(package), "{hint:?} does not name {package}");
            }
        }
    }

    #[test]
    fn camera_remedy_lists_detected_sources() {
        let cameras = vec![
            (
                "Primary camera".to_string(),
                gaze_core::config::DEFAULT_RGB_CAMERA.to_string(),
            ),
            (
                "Integrated Camera".to_string(),
                "pipewiresrc target-object=v4l2_input.pci-0000_00_14_0".to_string(),
            ),
        ];

        let remedy = detected_source_remedy(
            &cameras,
            "cameras.rgb",
            Some(gaze_core::config::DEFAULT_RGB_CAMERA),
        );
        assert!(remedy.contains("cameras.rgb"), "{remedy}");
        assert!(
            remedy.contains("\"pipewiresrc target-object=v4l2_input.pci-0000_00_14_0\""),
            "the detected source must be quoted verbatim for copy-paste: {remedy}"
        );
        assert!(
            !remedy.contains("\"primary\""),
            "the primary pseudo-source is not a selectable node: {remedy}"
        );
    }

    #[test]
    fn camera_remedy_only_offers_primary_where_it_is_valid() {
        let none_detected = vec![(
            "Primary camera".to_string(),
            gaze_core::config::DEFAULT_RGB_CAMERA.to_string(),
        )];

        let rgb = detected_source_remedy(
            &none_detected,
            "cameras.rgb",
            Some(gaze_core::config::DEFAULT_RGB_CAMERA),
        );
        assert!(rgb.contains("cameras.rgb"), "{rgb}");
        assert!(rgb.contains("\"primary\""), "{rgb}");

        let ir = detected_source_remedy(&[], "cameras.ir", None);
        assert!(ir.contains("cameras.ir"), "{ir}");
        assert!(
            !ir.contains("primary"),
            "cameras.ir has no primary fallback: {ir}"
        );
    }
}
