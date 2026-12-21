// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use gaze_core::config::DEFAULT_RGB_CAMERA;

use super::*;

pub fn enumerate_cameras() -> anyhow::Result<Vec<(String, String)>> {
    Ok(into_pairs(rgb_cameras()?))
}

pub fn enumerate_ir_cameras() -> anyhow::Result<Vec<(String, String)>> {
    Ok(into_pairs(ir_cameras()?))
}

fn rgb_cameras() -> anyhow::Result<Vec<CameraChoice>> {
    let mut cameras = vec![CameraEntry {
        display_name: PRIMARY_CAMERA_DISPLAY_NAME.to_string(),
        target: DEFAULT_RGB_CAMERA.to_string(),
        node: None,
    }];
    cameras.extend(collect_camera_entries(Some(true))?);
    Ok(label_camera_entries(cameras))
}

fn ir_cameras() -> anyhow::Result<Vec<CameraChoice>> {
    let mono = collect_camera_entries(Some(false))?;
    if !mono.is_empty() {
        return Ok(label_camera_entries(mono));
    }

    let all = collect_camera_entries(None)?;
    if all.len() < 2 {
        return Ok(Vec::new());
    }
    Ok(label_camera_entries(all))
}

fn into_pairs(choices: Vec<CameraChoice>) -> Vec<(String, String)> {
    choices
        .into_iter()
        .map(|choice| (choice.label, choice.target))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraChoice {
    pub label: String,
    pub target: String,
    pub node: Option<String>,
}

impl CameraChoice {
    pub fn new(label: impl Into<String>, target: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            target: target.into(),
            node: None,
        }
    }
}

/// Lists the RGB cameras with a trailing "None (IR only)" entry, kept last so an unlisted
/// configured source still falls back to the primary camera at index 0.
pub fn rgb_choices() -> anyhow::Result<Vec<CameraChoice>> {
    let mut options = rgb_cameras()?;
    options.push(CameraChoice::new(RGB_NONE_DISPLAY_NAME, ""));
    Ok(options)
}

/// Builds the IR picker with an explicit "None" entry, keeping list indexes consistent
/// across all front ends.
pub fn ir_choices() -> Vec<CameraChoice> {
    let mut options = vec![CameraChoice::new(IR_NONE_DISPLAY_NAME, "")];
    options.extend(ir_cameras().unwrap_or_default());
    options
}

pub fn find_source(options: &[CameraChoice], configured: &str) -> Option<usize> {
    if let Some(index) = options
        .iter()
        .position(|choice| choice.target == configured)
    {
        return Some(index);
    }
    let node = device_path(configured)?;
    options.iter().position(|choice| {
        choice
            .node
            .as_deref()
            .and_then(device_path)
            .is_some_and(|choice_node| choice_node == node)
    })
}

pub fn is_listed_source(options: &[CameraChoice], configured: &str) -> bool {
    find_source(options, configured).is_some()
}

pub fn source_index(options: &[CameraChoice], configured: &str) -> usize {
    find_source(options, configured).unwrap_or(0)
}

fn device_path(path: &str) -> Option<String> {
    let path = path.trim();
    if !path.starts_with("/dev/") {
        return None;
    }
    Some(
        std::fs::canonicalize(path)
            .map(|resolved| resolved.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.to_string()),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CameraEntry {
    pub(super) display_name: String,
    pub(super) target: String,
    pub(super) node: Option<String>,
}

pub(super) fn label_camera_entries(entries: Vec<CameraEntry>) -> Vec<CameraChoice> {
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for entry in &entries {
        *counts.entry(entry.display_name.clone()).or_default() += 1;
    }

    entries
        .into_iter()
        .map(|entry| {
            let shared = counts
                .get(&entry.display_name)
                .is_some_and(|count| *count > 1);
            let label = match &entry.node {
                Some(node) if shared => format!("{} ({node})", entry.display_name),
                _ => entry.display_name,
            };
            CameraChoice {
                label,
                target: entry.target,
                node: entry.node,
            }
        })
        .collect()
}

pub(super) fn collect_camera_entries(want_color: Option<bool>) -> anyhow::Result<Vec<CameraEntry>> {
    gstreamer::init()?;
    let monitor = gstreamer::DeviceMonitor::new();
    let caps = gstreamer::Caps::builder("video/x-raw").build();
    monitor.add_filter(Some("Video/Source"), Some(&caps));
    monitor.start()?;
    wait_for_device_updates(&monitor);
    let devices = monitor.devices();
    monitor.stop();

    let mut cameras: Vec<CameraEntry> = Vec::new();

    for device in devices {
        let display_name = device.display_name().to_string();
        if let Some(props) = device.properties() {
            if !props.has_name("pipewire-proplist") {
                continue;
            }
            let node = v4l2_node_of(&props);
            if want_color
                .is_some_and(|want_color| want_color != is_color_source(&device, node.as_deref()))
            {
                continue;
            }
            let Some(target) = pipewire_target(&props) else {
                continue;
            };
            let target = format!("pipewiresrc target-object={target}");
            if !cameras.iter().any(|entry| entry.target == target) {
                cameras.push(CameraEntry {
                    display_name,
                    target,
                    node,
                });
            }
        }
    }

    Ok(cameras)
}

pub(super) fn v4l2_node_of(props: &gstreamer::StructureRef) -> Option<String> {
    string_property(props, "api.v4l2.path")
        .filter(|path| path.starts_with("/dev/video"))
        .or_else(|| {
            string_property(props, "device.path").filter(|path| path.starts_with("/dev/video"))
        })
}

pub(super) fn wait_for_device_updates(monitor: &gstreamer::DeviceMonitor) {
    let bus = monitor.bus();
    while bus
        .timed_pop_filtered(
            gstreamer::ClockTime::from_mseconds(DEVICE_SETTLE_TIMEOUT_MS),
            &[
                gstreamer::MessageType::DeviceAdded,
                gstreamer::MessageType::DeviceRemoved,
            ],
        )
        .is_some()
    {}
}

pub(super) fn pipewire_target(props: &gstreamer::StructureRef) -> Option<String> {
    string_property(props, "node.name")
        .or_else(|| string_property(props, "object.serial"))
        .or_else(|| string_property(props, "object.id"))
        .or_else(|| string_property(props, "object.path"))
}

pub(super) fn string_property(props: &gstreamer::StructureRef, name: &str) -> Option<String> {
    if let Ok(value) = props.get::<String>(name) {
        Some(value)
    } else if let Ok(value) = props.get::<u64>(name) {
        Some(value.to_string())
    } else if let Ok(value) = props.get::<u32>(name) {
        Some(value.to_string())
    } else {
        None
    }
}

pub(super) fn is_color_source(device: &gstreamer::Device, node: Option<&str>) -> bool {
    if node.is_some_and(node_streams_ir_as_nv12)
        && device.caps().is_some_and(|caps| caps_are_only_nv12(&caps))
    {
        return false;
    }
    has_color_caps(device)
}

fn caps_are_only_nv12(caps: &gstreamer::CapsRef) -> bool {
    caps.size() > 0
        && caps.iter().all(|structure| {
            structure.name() == "video/x-raw"
                && raw_format(structure)
                    .is_some_and(|format| format.split(':').next().map(str::trim) == Some("NV12"))
        })
}

fn raw_format(structure: &gstreamer::StructureRef) -> Option<String> {
    let format = structure.get::<String>("format").ok()?;
    if format == "DMA_DRM" {
        return Some(structure.get::<String>("drm-format").unwrap_or(format));
    }
    Some(format)
}

pub(super) fn has_color_caps(device: &gstreamer::Device) -> bool {
    device.caps().is_none_or(|caps| caps_are_color(&caps))
}

fn caps_are_color(caps: &gstreamer::CapsRef) -> bool {
    let mut saw_raw_video = false;
    for structure in caps.iter() {
        if structure.name() != "video/x-raw" {
            continue;
        }

        saw_raw_video = true;
        let Some(format) = raw_format(structure) else {
            return true;
        };

        if !is_mono_format(&format) {
            return true;
        }
    }

    !saw_raw_video
}

pub(super) fn is_mono_format(format: &str) -> bool {
    let format = format.trim().to_ascii_uppercase();
    format.starts_with("GRAY")
        || format.starts_with("GREY")
        || matches!(format.as_str(), "R8" | "R16" | "Y8" | "Y16")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(display_name: &str, target: &str, node: Option<&str>) -> CameraEntry {
        CameraEntry {
            display_name: display_name.to_string(),
            target: format!("pipewiresrc target-object={target}"),
            node: node.map(str::to_string),
        }
    }

    #[test]
    fn shared_display_names_are_labelled_with_their_v4l2_node() {
        let labelled = label_camera_entries(vec![
            entry("ASUS 5M webcam (V4L2)", "cam0", Some("/dev/video0")),
            entry("ASUS 5M webcam (V4L2)", "cam2", Some("/dev/video2")),
        ]);

        assert_eq!(
            labelled
                .iter()
                .map(|choice| choice.label.as_str())
                .collect::<Vec<_>>(),
            vec![
                "ASUS 5M webcam (V4L2) (/dev/video0)",
                "ASUS 5M webcam (V4L2) (/dev/video2)"
            ]
        );
        assert_eq!(labelled[1].target, "pipewiresrc target-object=cam2");
    }

    #[test]
    fn a_unique_display_name_is_left_alone() {
        let labelled = label_camera_entries(vec![
            entry("Integrated Webcam", "cam0", Some("/dev/video0")),
            entry("IR Camera", "cam2", Some("/dev/video2")),
        ]);

        assert_eq!(labelled[0].label, "Integrated Webcam");
        assert_eq!(labelled[1].label, "IR Camera");
    }

    #[test]
    fn shared_display_names_without_a_node_stay_as_they_are() {
        let labelled = label_camera_entries(vec![
            entry("ASUS 5M webcam (V4L2)", "cam0", None),
            entry("ASUS 5M webcam (V4L2)", "cam2", Some("/dev/video2")),
        ]);

        assert_eq!(labelled[0].label, "ASUS 5M webcam (V4L2)");
        assert_eq!(labelled[1].label, "ASUS 5M webcam (V4L2) (/dev/video2)");
    }

    #[test]
    fn only_caps_that_offer_nothing_but_nv12_count_as_nv12() {
        gstreamer::init().unwrap();
        for (caps, expected) in [
            ("video/x-raw,format=NV12,width=640,height=480", true),
            (
                "video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=NV12;video/x-raw,format=NV12",
                true,
            ),
            ("video/x-raw,format=NV12;image/jpeg", false),
            ("video/x-raw,format=NV12;video/x-raw,format=YUY2", false),
            ("video/x-raw,format=GRAY8", false),
            ("video/x-raw", false),
        ] {
            let caps: gstreamer::Caps = caps.parse().unwrap();
            assert_eq!(caps_are_only_nv12(&caps), expected, "{caps}");
        }
        assert!(!caps_are_only_nv12(&gstreamer::Caps::new_empty()));
    }

    #[test]
    fn mono_format_detection_is_case_and_whitespace_insensitive() {
        for format in [
            "GRAY8", " gray16 ", "GREY", "grey12", "R8", "r16", "Y8", " y16 ",
        ] {
            assert!(is_mono_format(format), "{format} should be mono");
        }

        for format in ["RGB", "BGR", "RGBA", "YUY2", "NV12", "DMA_DRM", ""] {
            assert!(!is_mono_format(format), "{format} should be color/unknown");
        }
    }

    #[test]
    fn raw_formats_decide_color_even_when_mjpeg_is_offered() {
        gstreamer::init().unwrap();
        for (caps, expected) in [
            ("video/x-raw,format=GRAY8;image/jpeg", false),
            ("image/jpeg;video/x-raw,format=GRAY8", false),
            ("video/x-raw,format=GRAY8", false),
            ("image/jpeg;video/x-raw,format=YUY2", true),
            ("video/x-raw,format=GRAY8;video/x-raw,format=YUY2", true),
            ("image/jpeg", true),
        ] {
            let parsed: gstreamer::Caps = caps.parse().unwrap();
            assert_eq!(caps_are_color(&parsed), expected, "{caps}");
        }
    }

    fn sample_options() -> Vec<CameraChoice> {
        vec![
            CameraChoice::new(IR_NONE_DISPLAY_NAME, ""),
            CameraChoice::new("Integrated IR", "/dev/video2"),
            CameraChoice {
                label: "Integrated Camera".to_string(),
                target: "pipewiresrc target-object=v4l2_input.cam3".to_string(),
                node: Some("/dev/video93".to_string()),
            },
        ]
    }

    #[test]
    fn source_index_resolves_configured_targets() {
        let options = sample_options();
        assert_eq!(source_index(&options, ""), 0);
        assert_eq!(source_index(&options, "/dev/video2"), 1);
        assert_eq!(
            source_index(&options, "pipewiresrc target-object=v4l2_input.cam3"),
            2
        );
    }

    #[test]
    fn a_configured_v4l2_node_selects_the_pipewire_entry_behind_it() {
        let options = sample_options();
        assert!(is_listed_source(&options, "/dev/video93"));
        assert_eq!(source_index(&options, "/dev/video93"), 2);
    }

    #[test]
    fn only_device_paths_match_by_node() {
        assert_eq!(device_path("video93"), None);
        assert_eq!(device_path("usb:046d:085e"), None);
        assert_eq!(device_path("/dev/video93").as_deref(), Some("/dev/video93"));
    }

    #[test]
    fn source_index_falls_back_for_unlisted_targets() {
        let options = sample_options();
        assert!(!is_listed_source(&options, "/dev/video99"));
        assert_eq!(source_index(&options, "/dev/video99"), 0);
    }
}
