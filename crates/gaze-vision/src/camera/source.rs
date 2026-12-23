// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};

use gaze_core::config::{
    BridgeSource, CameraConfig, CameraSources, DEFAULT_RGB_CAMERA, NonphysicalRgbOptIn,
};
use gaze_core::ir::bridge::read_bridge_marker;
use gaze_core::ir::devices::{camera_function_of, find_device, usb_ids_of, video_driver};

use super::*;

const NV12_IR_CAMERAS: &[(u16, u16)] = &[(0x413c, 0xc015)];

pub(super) fn is_nv12_ir_camera(ids: (u16, u16)) -> bool {
    NV12_IR_CAMERAS.contains(&ids)
}

pub(super) fn node_streams_ir_as_nv12(node: &str) -> bool {
    usb_ids_of(node).is_some_and(is_nv12_ir_camera)
}

pub(super) fn requires_forced_ir_yuy2(vid: u16, pid: u16, want_color: bool) -> bool {
    !want_color && find_device(vid, pid).is_some_and(|device| device.requires_ir_yuy2)
}

/// Looks up this quirk by the resolved USB device, not by the source string. This lets
/// `usb:VVVV:PPPP`, `/dev/videoN`, and PipeWire sources all use the same device profile.
pub(super) fn node_requires_forced_ir_yuy2(node: &str, want_color: bool) -> bool {
    !want_color
        && usb_ids_of(node).is_some_and(|(vid, pid)| requires_forced_ir_yuy2(vid, pid, want_color))
}

#[derive(Debug, Clone)]
pub struct ConfiguredCameraSources {
    pub rgb: CameraSources,
    pub ir: String,
    pub ir_node: String,
    pub serial_capture: bool,
}

pub fn resolve_ir_source(cameras: &CameraConfig) -> Option<(String, String)> {
    let ir = cameras.ir.trim();
    if ir.is_empty() {
        None
    } else {
        let node = resolve_node(ir).unwrap_or_default();
        Some((ir.to_string(), node))
    }
}

pub fn resolve_rgb_source(cameras: &CameraConfig) -> Option<CameraSources> {
    (!cameras.rgb.is_empty()).then(|| cameras.rgb.clone())
}

pub fn resolve_configured_sources(cameras: &CameraConfig) -> ConfiguredCameraSources {
    let rgb = cameras.rgb.clone();
    let (ir, ir_node) = resolve_ir_source(cameras).unwrap_or_default();
    let serial_capture = match cameras.parallel_capture() {
        "always" => false,
        "auto" => {
            // Any fallback may be selected when capture opens. Only run in
            // parallel if every candidate is proven independent of IR.
            rgb.is_empty()
                || rgb.iter().any(|source| {
                    let rgb_node = resolve_node_for(source, true);
                    capture_must_serialize(rgb_node.as_deref(), non_empty(&ir_node))
                })
        }
        _ => true,
    };
    ConfiguredCameraSources {
        rgb,
        ir,
        ir_node,
        serial_capture,
    }
}

pub(super) fn non_empty(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}

pub(super) fn capture_must_serialize(rgb_node: Option<&str>, ir_node: Option<&str>) -> bool {
    let Some(ir) = ir_node else {
        return true;
    };
    match rgb_node {
        Some(rgb) if rgb == ir => true,
        Some(rgb) => functions_must_serialize(camera_function_of(rgb), camera_function_of(ir)),
        None => serialize_for_unresolved_rgb(
            &color_camera_functions(),
            camera_function_of(ir).as_deref(),
        ),
    }
}

pub(super) fn functions_must_serialize(
    rgb_function: Option<String>,
    ir_function: Option<String>,
) -> bool {
    // Different video nodes can share one UVC function and cannot necessarily stream together.
    // Unknown identities must serialize too; only proven distinct functions run concurrently.
    match (rgb_function, ir_function) {
        (Some(rgb), Some(ir)) => rgb == ir,
        _ => true,
    }
}

pub(super) fn color_camera_functions() -> Vec<String> {
    v4l2_nodes_with_color(true)
        .iter()
        .filter_map(|node| camera_function_of(node))
        .collect()
}

pub(super) fn serialize_for_unresolved_rgb(
    color_functions: &[String],
    ir_function: Option<&str>,
) -> bool {
    let Some(ir_function) = ir_function else {
        return true;
    };
    color_functions.is_empty()
        || color_functions
            .iter()
            .any(|function| function == ir_function)
}

pub fn preferred_capture_source(cameras: &CameraConfig) -> (CameraSources, bool) {
    if let Some(rgb_source) = resolve_rgb_source(cameras) {
        (rgb_source, false)
    } else if let Some((ir_source, _)) = resolve_ir_source(cameras) {
        (ir_source.into(), true)
    } else {
        (DEFAULT_RGB_CAMERA.into(), false)
    }
}

pub fn resolve_node(source: &str) -> Option<String> {
    resolve_node_for(source, false)
}

pub fn resolve_node_for(source: &str, want_color: bool) -> Option<String> {
    let source = source.trim();
    if source.is_empty() {
        return None;
    }

    if let Some((vid, pid)) = parse_usb_spec(source) {
        return resolve_usb_video_node(vid, pid, want_color);
    }

    if let Some(pos) = source.find("/dev/video") {
        let prefix_len = "/dev/video".len();
        let tail = &source[pos + prefix_len..];
        let end_digits = tail
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(tail.len());
        return (end_digits > 0).then(|| format!("/dev/video{}", &tail[..end_digits]));
    }

    let target = source.strip_prefix("pipewiresrc target-object=")?.trim();

    let target = target.trim_matches(|c| c == '"' || c == '\'');

    // Fast path: resolve udev /dev/v4l/by-path directly without spawning GstDeviceMonitor
    // (which probes libcamera and blocks ~230ms per unlock).
    let guess = match pipewire_target_node(target, want_color) {
        Some(TargetNode::Exact(node)) => return Some(node),
        Some(TargetNode::Guess(node)) => Some(node),
        None => None,
    };
    let cache_key = guess.as_deref().and_then(|node| {
        Some(target_cache_key(
            target,
            want_color,
            node,
            &node_identity(node)?,
        ))
    });
    if let Some(node) = cache_key.as_deref().and_then(cached_target_node) {
        return Some(node);
    }

    if gstreamer::init().is_err() {
        return guess;
    }
    let monitor = gstreamer::DeviceMonitor::new();
    let caps = gstreamer::Caps::builder("video/x-raw").build();
    monitor.add_filter(Some("Video/Source"), Some(&caps));
    if monitor.start().is_err() {
        return guess;
    }
    wait_for_device_updates(&monitor);
    let devices = monitor.devices();
    monitor.stop();

    let found = devices.iter().find_map(|device| {
        let props = device.properties()?;
        (pipewire_target(&props)? == target).then(|| v4l2_node_of(&props))?
    });
    let resolved = found.or(guess);
    if let (Some(key), Some(node)) = (cache_key, resolved.as_deref()) {
        remember_target_node(key, node);
    }
    resolved
}

static TARGET_NODE_CACHE: std::sync::Mutex<Vec<(String, String)>> =
    std::sync::Mutex::new(Vec::new());

fn target_cache_key(target: &str, want_color: bool, guess: &str, identity: &str) -> String {
    format!("{target}|{want_color}|{guess}|{identity}")
}

fn cached_target_node(key: &str) -> Option<String> {
    TARGET_NODE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find_map(|(cached, node)| (cached == key).then(|| node.clone()))
}

fn remember_target_node(key: String, node: &str) {
    let mut cache = TARGET_NODE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let lookup = key.splitn(3, '|').take(2).collect::<Vec<_>>().join("|") + "|";
    cache.retain(|(cached, _)| !cached.starts_with(&lookup));
    cache.push((key, node.to_string()));
}

fn node_identity(node: &str) -> Option<String> {
    let class = std::path::Path::new(V4L2_CLASS_DIR).join(node.strip_prefix("/dev/")?);
    let real = std::fs::canonicalize(&class).ok()?;
    let dev = std::fs::read_to_string(class.join("dev")).ok()?;
    let devnum = real
        .ancestors()
        .find_map(|dir| std::fs::read_to_string(dir.join("devnum")).ok())
        .unwrap_or_default();
    Some(format!(
        "{}|{}|{}",
        real.display(),
        dev.trim(),
        devnum.trim()
    ))
}

/// A GStreamer source element, or a request to resolve a USB VID:PID to a
/// concrete V4L2 node at open time.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SourceElement {
    Element(String),
    ResolveUsb {
        vid: u16,
        pid: u16,
        want_color: bool,
    },
}

/// Turn a configured `rgb`/`ir` value into a GStreamer source element. `primary` needs a PipeWire
/// session; node and `usb:` specs use `v4l2src`, which still works in greeters that have none.
pub(super) fn classify_source(source: &str, want_color: bool) -> anyhow::Result<SourceElement> {
    let source = source.trim();
    if source.is_empty() {
        anyhow::bail!(
            "camera source cannot be empty; use \"primary\", \"/dev/video<n>\", \"usb:VVVV:PPPP\", \"libcamera:<name>\", or a GStreamer source"
        );
    }
    if source == DEFAULT_RGB_CAMERA {
        return Ok(SourceElement::Element("pipewiresrc".to_string()));
    }
    if let Some((vid, pid)) = parse_usb_spec(source) {
        return Ok(SourceElement::ResolveUsb {
            vid,
            pid,
            want_color,
        });
    }
    if source.starts_with("usb:") {
        anyhow::bail!("invalid USB camera spec {source:?}; expected usb:VVVV:PPPP (hex VID:PID)");
    }
    if source.starts_with("/dev/video") {
        if !is_video_node(source) {
            anyhow::bail!("invalid V4L2 camera node {source:?}; expected /dev/video<number>");
        }
        return Ok(SourceElement::Element(format!("v4l2src device={source}")));
    }
    if source.starts_with(LIBCAMERA_SOURCE_PREFIX) {
        let Some(name) = parse_libcamera_spec(source) else {
            anyhow::bail!(
                "invalid libcamera camera spec {source:?}; expected libcamera:<camera name>"
            );
        };
        return Ok(SourceElement::Element(libcamera_source_element(name)));
    }
    Ok(SourceElement::Element(source.to_string()))
}

/// Checks the form of a source only, so a camera that is unplugged right now still passes.
pub fn validate_source(source: &str) -> anyhow::Result<()> {
    let SourceElement::Element(element) = classify_source(source, true)? else {
        return Ok(());
    };
    let name = element.split_whitespace().next().unwrap_or_default();
    anyhow::ensure!(
        name.ends_with("src") || element.contains('!') || element.starts_with("/dev/v4l/"),
        "{source:?} is not a camera source; use \"primary\", \"/dev/video<n>\", \"usb:VVVV:PPPP\", \"libcamera:<name>\", or a GStreamer source"
    );
    Ok(())
}

/// Whether the daemon accepts this form of source, which rules out custom pipelines.
pub fn is_privileged_source(source: &str) -> bool {
    let source = source.trim();
    source == DEFAULT_RGB_CAMERA
        || parse_usb_spec(source).is_some()
        || is_video_node(source)
        || parse_libcamera_spec(source).is_some()
        || v4l2_fallback_for(source) != V4l2Fallback::None
}

/// Parse a `usb:VVVV:PPPP` spec (hex VID:PID) into its numeric ids.
pub fn parse_usb_spec(source: &str) -> Option<(u16, u16)> {
    let (vid, pid) = source.trim().strip_prefix("usb:")?.split_once(':')?;
    let vid = u16::from_str_radix(vid.trim(), 16).ok()?;
    let pid = u16::from_str_radix(pid.trim(), 16).ok()?;
    Some((vid, pid))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct VideoNodeInfo {
    pub(super) node: String,
    pub(super) vid: u16,
    pub(super) pid: u16,
    pub(super) is_color: bool,
}

/// Pick the `/dev/video<n>` node for `vid:pid` with the requested color-ness, lowest-numbered
/// first so the choice stays stable across boots.
pub(super) fn select_usb_node(
    nodes: &[VideoNodeInfo],
    vid: u16,
    pid: u16,
    want_color: bool,
) -> Option<String> {
    let matching_nodes = || nodes.iter().filter(|n| n.vid == vid && n.pid == pid);

    matching_nodes()
        .filter(|n| n.is_color == want_color)
        .min_by_key(|n| video_node_index(&n.node).unwrap_or(u32::MAX))
        .map(|n| n.node.clone())
        .or_else(|| {
            // Single-node Windows Hello cameras expose RGB and IR through one UVC node, so no
            // mono node is advertised. Elsewhere a missing mono node means IR really is absent.
            if want_color || !requires_forced_ir_yuy2(vid, pid, want_color) {
                return None;
            }

            matching_nodes()
                .min_by_key(|n| video_node_index(&n.node).unwrap_or(u32::MAX))
                .map(|n| n.node.clone())
        })
}

fn is_video_node(source: &str) -> bool {
    source
        .strip_prefix("/dev/video")
        .is_some_and(|index| !index.is_empty() && index.chars().all(|c| c.is_ascii_digit()))
}

pub(super) fn video_node_index(node: &str) -> Option<u32> {
    node.strip_prefix("/dev/video")?.parse().ok()
}

/// Scan V4L2 nodes for one matching `vid:pid` with the requested color-ness; ids come from sysfs.
pub(super) fn resolve_usb_video_node(vid: u16, pid: u16, want_color: bool) -> Option<String> {
    let nodes: Vec<VideoNodeInfo> = v4l2_source_nodes()
        .into_iter()
        .filter_map(|(node, is_color)| {
            let (vid, pid) = usb_ids_of(&node)?;
            Some(VideoNodeInfo {
                node,
                vid,
                pid,
                is_color,
            })
        })
        .collect();
    select_usb_node(&nodes, vid, pid, want_color)
}

pub(super) fn first_v4l2_node(want_color: bool) -> Option<String> {
    v4l2_nodes_with_color(want_color).into_iter().next()
}

pub(super) fn v4l2_nodes_with_color(want_color: bool) -> Vec<String> {
    v4l2_source_nodes()
        .into_iter()
        .filter_map(|(node, is_color)| (is_color == want_color).then_some(node))
        .collect()
}

type V4l2Nodes = Vec<(String, bool)>;

static V4L2_NODE_CACHE: std::sync::Mutex<Option<(Vec<String>, V4l2Nodes)>> =
    std::sync::Mutex::new(None);

fn v4l2_source_nodes() -> V4l2Nodes {
    cached_nodes(
        &V4L2_NODE_CACHE,
        v4l2_fingerprint(),
        probe_v4l2_source_nodes,
    )
}

fn cached_nodes(
    cache: &std::sync::Mutex<Option<(Vec<String>, V4l2Nodes)>>,
    fingerprint: Vec<String>,
    probe: impl FnOnce() -> V4l2Nodes,
) -> V4l2Nodes {
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_print, nodes)) = cache.as_ref()
        && *cached_print == fingerprint
    {
        return nodes.clone();
    }
    let nodes = probe();
    *cache = (!nodes.is_empty() && !fingerprint.is_empty()).then(|| (fingerprint, nodes.clone()));
    nodes
}

fn v4l2_fingerprint() -> Vec<String> {
    let mut entries: Vec<String> = std::fs::read_dir(V4L2_CLASS_DIR)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            let path = entry.path();
            let real = std::fs::canonicalize(&path).unwrap_or_default();
            let dev = std::fs::read_to_string(path.join("dev")).unwrap_or_default();
            let devnum = std::fs::canonicalize(path.join("device"))
                .ok()
                .and_then(|device| {
                    device
                        .ancestors()
                        .find_map(|dir| std::fs::read_to_string(dir.join("devnum")).ok())
                })
                .unwrap_or_default();
            format!(
                "{}|{}|{}|{}",
                entry.file_name().to_string_lossy(),
                real.display(),
                dev.trim(),
                devnum.trim()
            )
        })
        .collect();
    entries.sort();
    entries
}

/// Every V4L2 capture node and whether it is color, lowest-numbered first. Enumeration goes
/// through the plain V4L2 provider, so it still answers in a greeter that has no PipeWire session.
fn probe_v4l2_source_nodes() -> V4l2Nodes {
    if gstreamer::init().is_err() {
        return Vec::new();
    }
    // Probe the provider directly: a DeviceMonitor drops its devices whenever the libcamera
    // provider is present (it hides v4l2deviceprovider), leaving no node without PipeWire.
    let Some(provider) = gstreamer::DeviceProviderFactory::by_name("v4l2deviceprovider") else {
        return Vec::new();
    };
    let devices = provider.devices();
    let raw_caps = gstreamer::Caps::builder("video/x-raw").build();

    let mut seen = std::collections::HashSet::new();
    let mut nodes: Vec<(String, bool)> = devices
        .iter()
        .filter(|device| is_raw_video_source(device, &raw_caps))
        .filter_map(|device| {
            let node = device_video_node(device)?;
            seen.insert(node.clone()).then(|| {
                let color = is_color_source(device, Some(&node));
                (node, color)
            })
        })
        .collect();
    nodes.sort_by_key(|(node, _)| video_node_index(node).unwrap_or(u32::MAX));
    nodes
}

fn is_raw_video_source(device: &gstreamer::Device, raw_caps: &gstreamer::Caps) -> bool {
    device.has_classes("Video/Source")
        && device
            .caps()
            .is_some_and(|caps| caps.can_intersect(raw_caps))
}

pub(super) fn device_video_node(device: &gstreamer::Device) -> Option<String> {
    let props = device.properties()?;
    if let Some(path) = string_property(&props, "api.v4l2.path")
        && path.starts_with("/dev/video")
    {
        return Some(path);
    }
    let path = string_property(&props, "device.path")?;
    path.starts_with("/dev/video").then_some(path)
}

/// True when the node has a PCI or USB device ancestor, or a platform device that firmware
/// (device tree or ACPI) describes, like SoC ISPs. Test drivers such as vivid register
/// platform devices too, but nothing in firmware vouches for them.
pub fn is_physical_node(node: &str) -> bool {
    if video_node_index(node).is_none() {
        return false;
    }
    let name = node.strip_prefix("/dev/").unwrap();
    std::fs::canonicalize(
        std::path::Path::new(V4L2_CLASS_DIR)
            .join(name)
            .join("device"),
    )
    .is_ok_and(|path| has_physical_bus_ancestor(&path))
}

fn has_physical_bus_ancestor(path: &std::path::Path) -> bool {
    path.ancestors().any(|ancestor| {
        let Ok(bus) = std::fs::canonicalize(ancestor.join("subsystem")) else {
            return false;
        };
        match bus.file_name().and_then(|name| name.to_str()) {
            Some("pci" | "usb") => true,
            Some("platform") => {
                ancestor.join("of_node").exists() || ancestor.join("firmware_node").exists()
            }
            _ => false,
        }
    })
}

/// Gates opening `node` for privileged capture. Physical nodes always pass. A virtual node
/// (for example a v4l2loopback fed by a userspace bridge for an IPU6 sensor) passes only when
/// `bridge` — the operator-declared `cameras.ir_source_marker`/`ir_source_driver` — proves
/// which physical camera feeds it, or the RGB-only `opt_in` vouches for it.
pub(super) fn check_trusted_node(
    node: &str,
    bridge: Option<BridgeSource<'_>>,
    opt_in: NonphysicalRgbOptIn,
) -> anyhow::Result<()> {
    if is_physical_node(node) {
        return Ok(());
    }
    if std::fs::symlink_metadata(node).is_err() {
        anyhow::bail!("camera {node} is not connected");
    }
    let voucher = if opt_in.enabled {
        "cameras.allow_nonphysical_rgb vouches for it".to_string()
    } else {
        let Some(bridge) = bridge else {
            anyhow::bail!("refusing {node}: not a physical camera (virtual or loopback?)")
        };
        let source = check_bridge_marker(node, &bridge)
            .map_err(|err| anyhow::anyhow!("refusing {node}: {err:#}"))?;
        format!(
            "bridge marker {} vouches for physical source {source}",
            bridge.marker
        )
    };
    // Anyone able to feed a virtual node could pass recorded footage off as the real sensor.
    if !opt_in.allow_untrusted_writers && node_grants_untrusted_write(node) {
        anyhow::bail!(
            "refusing {node}: it is writable by unprivileged users, so recorded footage could be \
             replayed into it; restrict the node (for example drop the uaccess tag and use \
             root:video 0660 permissions) or set cameras.allow_untrusted_rgb_writers"
        );
    }
    info!("{node} is virtual; {voucher}");
    Ok(())
}

/// Validates the provenance `bridge` declares for the virtual capture `node`: the marker must
/// name a physical `/dev/video*` node that is bound to `bridge.source_driver` when a driver is
/// pinned. Returns the source node.
pub fn check_bridge_marker(node: &str, bridge: &BridgeSource<'_>) -> anyhow::Result<String> {
    let marker = read_bridge_marker(bridge.marker)?;
    if let Some(sink) = &marker.sink
        && !same_char_device(sink, node)
    {
        anyhow::bail!("bridge marker {} feeds {sink}, not {node}", bridge.marker);
    }
    let source = marker.source;
    if !is_physical_node(&source) {
        anyhow::bail!(
            "bridge marker {} names {source}, which is not a physical camera",
            bridge.marker
        );
    }
    if let Some(expected) = bridge.source_driver {
        let actual = video_driver(&source);
        if actual.as_deref() != Some(expected) {
            anyhow::bail!(
                "bridge source {source} is bound to {}, expected {expected}",
                actual.as_deref().unwrap_or("no driver")
            );
        }
    }
    Ok(source)
}

fn same_char_device(a: &str, b: &str) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => {
            a.file_type().is_char_device() && b.file_type().is_char_device() && a.rdev() == b.rdev()
        }
        _ => false,
    }
}

/// True when `node` can be written by processes other than root or members of its group — the
/// replay vector a trusted bridge node must not have: anyone able to feed the node could pass
/// recorded footage off as the real sensor.
pub fn node_grants_untrusted_write(node: &str) -> bool {
    std::fs::metadata(node).is_ok_and(|metadata| {
        metadata.mode() & 0o002 != 0
            || (metadata.uid() != 0 && metadata.mode() & 0o200 != 0)
            || acl_grants_named_write(node)
    })
}

/// True when the node's POSIX ACL grants write to a named user or group (for example the
/// `uaccess` entry udev adds for the seat user).
fn acl_grants_named_write(node: &str) -> bool {
    let Ok(path) = std::ffi::CString::new(node) else {
        return false;
    };
    let name = c"system.posix_acl_access".as_ptr();
    let size = unsafe { libc::getxattr(path.as_ptr(), name, std::ptr::null_mut(), 0) };
    if size <= 4 {
        return false;
    }
    let mut buffer = vec![0u8; size as usize];
    let read = unsafe {
        libc::getxattr(
            path.as_ptr(),
            name,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    read > 4 && acl_xattr_grants_named_write(&buffer[..read as usize])
}

/// POSIX ACL xattr payload: a 4-byte header then 8-byte entries of tag, permissions, id.
/// Write to a named `ACL_USER` (0x02) or `ACL_GROUP` (0x08) entry grants write beyond the
/// owning user and group; named entries are limited by the `ACL_MASK` (0x10) entry.
fn acl_xattr_grants_named_write(xattr: &[u8]) -> bool {
    const ACL_USER: u16 = 0x02;
    const ACL_GROUP: u16 = 0x08;
    const ACL_MASK: u16 = 0x10;
    let Some(entries) = xattr.get(4..) else {
        return false;
    };
    let entries = entries.as_chunks::<8>().0;
    let mask = entries
        .iter()
        .find(|entry| u16::from_le_bytes([entry[0], entry[1]]) == ACL_MASK)
        .map(|entry| u16::from_le_bytes([entry[2], entry[3]]));
    entries.iter().any(|entry| {
        let tag = u16::from_le_bytes([entry[0], entry[1]]);
        let perm = u16::from_le_bytes([entry[2], entry[3]]);
        let effective = mask.map_or(perm, |mask| perm & mask);
        matches!(tag, ACL_USER | ACL_GROUP) && effective & 0x2 != 0
    })
}

fn select_physical_node(
    nodes: impl IntoIterator<Item = String>,
    mut is_physical: impl FnMut(&str) -> bool,
    allow_nonphysical: bool,
) -> Option<String> {
    let nodes: Vec<String> = nodes.into_iter().collect();
    let first = nodes.first().cloned();
    nodes
        .into_iter()
        .find(|node| is_physical(node))
        .or(first.filter(|_| allow_nonphysical))
}

fn pick_v4l2_node(want_color: bool, allow_nonphysical: bool) -> Option<String> {
    select_physical_node(
        v4l2_nodes_with_color(want_color),
        is_physical_node,
        allow_nonphysical,
    )
}

pub fn resolve_privileged_node(
    source: &str,
    want_color: bool,
    allow_nonphysical: bool,
) -> Option<String> {
    let source = source.trim();
    if source.is_empty() {
        return None;
    }
    if source == DEFAULT_RGB_CAMERA {
        return pick_v4l2_node(want_color, allow_nonphysical);
    }
    if let Some((vid, pid)) = parse_usb_spec(source) {
        return resolve_usb_video_node(vid, pid, want_color);
    }
    if source.starts_with("/dev/video") {
        return is_video_node(source).then(|| source.to_string());
    }
    match v4l2_fallback_for(source) {
        V4l2Fallback::AnyDevice => pick_v4l2_node(want_color, allow_nonphysical),
        V4l2Fallback::SameNode(target) => node_from_pipewire_target(&target, want_color),
        V4l2Fallback::None => None,
    }
}

pub(super) fn libcamera_fallback_applies(
    camera_source: &str,
    want_color: bool,
    failed_node: Option<&str>,
) -> bool {
    want_color
        && camera_source.trim() == DEFAULT_RGB_CAMERA
        && failed_node.is_none_or(node_requires_media_controller)
}

pub(super) const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;

pub(super) const V4L2_CAP_VIDEO_CAPTURE_MPLANE: u32 = 0x0000_1000;

pub(super) const V4L2_CAP_IO_MC: u32 = 0x2000_0000;

pub(super) const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;

#[repr(C)]
pub(super) struct V4l2Capability {
    pub(super) _driver: [u8; 16],
    pub(super) _card: [u8; 32],
    pub(super) _bus_info: [u8; 32],
    pub(super) _version: u32,
    pub(super) capabilities: u32,
    pub(super) device_caps: u32,
    pub(super) _reserved: [u32; 3],
}

mod ioctl {
    nix::ioctl_read!(querycap, b'V', 0, super::V4l2Capability);
}

pub(super) fn effective_device_caps(capabilities: u32, device_caps: u32) -> u32 {
    if capabilities & V4L2_CAP_DEVICE_CAPS != 0 {
        device_caps
    } else {
        capabilities
    }
}

pub(super) fn query_v4l2_device_caps(node: &str) -> Option<u32> {
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(node)
        .ok()?;
    query_fd_device_caps(file.as_raw_fd()).ok()
}

pub(super) fn query_fd_device_caps(fd: std::os::fd::RawFd) -> nix::Result<u32> {
    let mut cap = V4l2Capability {
        _driver: [0; 16],
        _card: [0; 32],
        _bus_info: [0; 32],
        _version: 0,
        capabilities: 0,
        device_caps: 0,
        _reserved: [0; 3],
    };
    unsafe { ioctl::querycap(fd, &mut cap) }?;
    Ok(effective_device_caps(cap.capabilities, cap.device_caps))
}

pub(super) fn node_supports_video_capture(node: &str) -> bool {
    query_v4l2_device_caps(node)
        .is_some_and(|caps| caps & (V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_VIDEO_CAPTURE_MPLANE) != 0)
}

pub(super) fn node_requires_media_controller(node: &str) -> bool {
    query_v4l2_device_caps(node).is_some_and(|caps| caps & V4L2_CAP_IO_MC != 0)
}

pub(super) fn libcamera_color_source() -> Option<String> {
    gstreamer::ElementFactory::find("libcamerasrc")?;
    let monitor = gstreamer::DeviceMonitor::new();
    monitor.add_filter(Some("Video/Source"), None);
    monitor.start().ok()?;
    wait_for_device_updates(&monitor);
    let devices = monitor.devices();
    monitor.stop();

    devices
        .iter()
        .filter(|device| has_color_caps(device))
        .find_map(|device| {
            let element = device.create_element(None).ok()?;
            let factory = element.factory()?;
            if factory.name().as_str() != "libcamerasrc" {
                return None;
            }
            let name = element.property::<Option<String>>("camera-name")?;
            Some(libcamera_source_element(&name))
        })
}

/// libcamera logs the cause to stderr, not the bus. When its software ISP cannot start its IPA,
/// it offers only raw Bayer, which the pipeline cannot take.
pub(super) fn libcamera_negotiation_hint(detail: &str) -> Option<&'static str> {
    detail.contains("not-negotiated").then_some(
        ". libcamera offered no processed format, usually because its software ISP failed to \
         start; if `journalctl -u gazed` shows `Failed to fork`, update libcamera \
         (see https://gaze.gundulabs.com/guide/troubleshooting)",
    )
}

pub(super) fn libcamera_camera_missing(detail: &str) -> bool {
    detail
        .to_ascii_lowercase()
        .contains("could not find a camera")
}

pub(super) fn libcamera_missing_hint(detail: &str) -> Option<&'static str> {
    libcamera_camera_missing(detail).then_some(
        ". libcamera does not list a camera while another program is using it, so close other \
         camera apps, check that the camera is connected, or pick a name from `cam --list`",
    )
}

fn libcamera_eventually_lists(mut lists: impl FnMut(&[String]) -> bool) -> bool {
    for attempt in 1..=PRIVILEGED_BUSY_ATTEMPTS {
        if lists(libcamera_camera_names().as_slice()) {
            return true;
        }
        if attempt < PRIVILEGED_BUSY_ATTEMPTS {
            std::thread::sleep(PRIVILEGED_BUSY_RETRY_DELAY);
        }
    }
    false
}

pub(super) fn libcamera_source_element(camera_name: &str) -> String {
    let escaped = camera_name.replace('\\', "\\\\").replace('"', "\\\"");
    format!("libcamerasrc camera-name=\"{escaped}\"")
}

/// Prefix that names a libcamera camera directly, e.g. `libcamera:\_SB_.PC00.LNK0` for an Intel
/// IPU6/IPU7 MIPI sensor whose `/dev/video*` nodes are raw capture nodes only libcamera can drive.
pub(super) const LIBCAMERA_SOURCE_PREFIX: &str = "libcamera:";

pub fn parse_libcamera_spec(source: &str) -> Option<&str> {
    source
        .trim()
        .strip_prefix(LIBCAMERA_SOURCE_PREFIX)
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

pub(super) const PIPEWIRE_LIBCAMERA_NODE_PREFIX: &str = "libcamera_input.";

pub(super) fn pipewire_libcamera_target(source: &str) -> Option<String> {
    let V4l2Fallback::SameNode(target) = v4l2_fallback_for(source.trim()) else {
        return None;
    };
    target
        .starts_with(PIPEWIRE_LIBCAMERA_NODE_PREFIX)
        .then_some(target)
}

/// Mirrors WirePlumber's Lua `gsub`, which turns each byte outside `[A-Za-z0-9_.-]` into `_`.
pub(super) fn wireplumber_sanitize(name: &str) -> String {
    name.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.') {
                b as char
            } else {
                '_'
            }
        })
        .collect()
}

pub(super) fn libcamera_camera_for_target<'a>(
    target: &str,
    cameras: &'a [String],
) -> Option<&'a str> {
    let id = target.strip_prefix(PIPEWIRE_LIBCAMERA_NODE_PREFIX)?;
    let find = |id: &str| {
        cameras
            .iter()
            .find(|camera| wireplumber_sanitize(camera) == id)
            .map(String::as_str)
    };
    find(id).or_else(|| without_dedup_suffix(id).and_then(find))
}

/// Accepts the `libcamera_input.<id>` target the GUI saves as well as `libcamera:<name>`. The
/// daemon opens that camera with its own libcamera and never reads from the PipeWire session.
pub(super) fn libcamera_camera_for_source(source: &str) -> Option<String> {
    if let Some(name) = parse_libcamera_spec(source) {
        return Some(name.to_string());
    }
    let target = pipewire_libcamera_target(source)?;
    libcamera_camera_for_target(&target, &libcamera_camera_names()).map(str::to_string)
}

pub fn libcamera_camera_names() -> Vec<String> {
    if gstreamer::init().is_err() {
        return Vec::new();
    }
    // Probe the provider directly: in a session with PipeWire, a DeviceMonitor hides
    // libcameraprovider behind pipewiredeviceprovider and reports only pipewiresrc devices.
    let Some(provider) = gstreamer::DeviceProviderFactory::by_name("libcameraprovider") else {
        return Vec::new();
    };
    provider
        .devices()
        .iter()
        .filter_map(|device| {
            let element = device.create_element(None).ok()?;
            element.property::<Option<String>>("camera-name")
        })
        .collect()
}

pub(super) const V4L2_BY_PATH_DIR: &str = "/dev/v4l/by-path";

/// PipeWire names a V4L2 camera `v4l2_input.<udev ID_PATH>` with `:` rewritten as `_`, and udev
/// links that path under `/dev/v4l/by-path`, so a pinned target still resolves with no session.
pub(super) fn v4l2_by_path_for_target(target: &str) -> Option<String> {
    let by_path = target.strip_prefix("v4l2_input.")?;
    (!by_path.is_empty()).then(|| by_path.replace('_', ":"))
}

pub(super) fn without_dedup_suffix(by_path: &str) -> Option<&str> {
    let (base, counter) = by_path.rsplit_once('.')?;
    (!base.is_empty() && !counter.is_empty() && counter.chars().all(|c| c.is_ascii_digit()))
        .then_some(base)
}

/// The nodes udev links for one `by-path`, lowest `video-index` first.
pub(super) fn nodes_for_by_path(by_path: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(V4L2_BY_PATH_DIR) else {
        return Vec::new();
    };

    let mut indexed: Vec<(u32, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let link = entry.file_name().into_string().ok()?;
            let index = link
                .strip_prefix(by_path)?
                .strip_prefix("-video-index")?
                .parse()
                .ok()?;
            let node = std::fs::canonicalize(entry.path()).ok()?;
            Some((index, node.to_str()?.to_string()))
        })
        .collect();
    indexed.sort();

    let mut seen = std::collections::HashSet::new();
    indexed
        .into_iter()
        .filter_map(|(_, node)| seen.insert(node.clone()).then_some(node))
        .collect()
}

fn pipewire_target_lookup(target: &str) -> Option<(Vec<String>, bool)> {
    let by_path = v4l2_by_path_for_target(target)?;
    let nodes = nodes_for_by_path(&by_path);
    if nodes.is_empty()
        && let Some(base) = without_dedup_suffix(&by_path)
    {
        return Some((nodes_for_by_path(base), false));
    }
    Some((nodes, true))
}

pub(super) fn pipewire_target_nodes(target: &str) -> Option<Vec<String>> {
    pipewire_target_lookup(target).map(|(nodes, _)| nodes)
}

const V4L2_CLASS_DIR: &str = "/sys/class/video4linux";

fn usb_camera_present(class_dir: &std::path::Path, vid: u16, pid: u16) -> bool {
    match std::fs::read_dir(class_dir) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .any(|name| name.starts_with("video") && usb_ids_of(&name) == Some((vid, pid))),
        Err(err) => err.kind() != std::io::ErrorKind::NotFound,
    }
}

pub fn camera_disconnected(source: &str, want_color: bool, allow_nonphysical: bool) -> bool {
    let source = source.trim();
    if let Some(name) = parse_libcamera_spec(source) {
        return !libcamera_eventually_lists(|cameras| cameras.iter().any(|camera| camera == name));
    }
    if let Some(target) = pipewire_libcamera_target(source) {
        return !libcamera_eventually_lists(|cameras| {
            libcamera_camera_for_target(&target, cameras).is_some()
        });
    }
    if let V4l2Fallback::SameNode(target) = v4l2_fallback_for(source) {
        return pipewire_target_nodes(&target).is_some_and(|nodes| nodes.is_empty());
    }
    if let Some((vid, pid)) = parse_usb_spec(source) {
        return !usb_camera_present(std::path::Path::new(V4L2_CLASS_DIR), vid, pid);
    }
    if source.starts_with("/dev/video") {
        return resolve_privileged_node(source, want_color, allow_nonphysical)
            .is_some_and(|node| !std::path::Path::new(&node).exists());
    }
    let names_device = source == DEFAULT_RGB_CAMERA || source == "pipewiresrc";
    names_device && resolve_privileged_node(source, want_color, allow_nonphysical).is_none()
}

pub(super) fn select_capture_nodes(
    nodes: &[String],
    mut is_capture: impl FnMut(&str) -> bool,
) -> Vec<String> {
    nodes
        .iter()
        .filter(|node| is_capture(node))
        .cloned()
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum TargetNode {
    Exact(String),
    Guess(String),
}

impl TargetNode {
    fn into_node(self) -> String {
        match self {
            Self::Exact(node) | Self::Guess(node) => node,
        }
    }
}

pub(super) fn pick_target_node(
    nodes: &[String],
    is_capture: impl FnMut(&str) -> bool,
    capturable: impl FnOnce() -> Vec<String>,
) -> Option<TargetNode> {
    match nodes {
        [] => return None,
        [only] => return Some(TargetNode::Exact(only.clone())),
        _ => {}
    }
    let capture_nodes = select_capture_nodes(nodes, is_capture);
    if let [only] = capture_nodes.as_slice() {
        return Some(TargetNode::Exact(only.clone()));
    }
    let candidates = if capture_nodes.is_empty() {
        nodes
    } else {
        capture_nodes.as_slice()
    };
    let capturable = capturable();
    candidates
        .iter()
        .find(|node| capturable.contains(node))
        .or_else(|| candidates.first())
        .cloned()
        .map(TargetNode::Guess)
}

fn pipewire_target_node(target: &str, want_color: bool) -> Option<TargetNode> {
    let (nodes, exact_path) = pipewire_target_lookup(target)?;
    let picked = pick_target_node(&nodes, node_supports_video_capture, || {
        v4l2_nodes_with_color(want_color)
    })?;
    Some(match picked {
        TargetNode::Exact(node) if !exact_path => TargetNode::Guess(node),
        picked => picked,
    })
}

/// Resolves a pinned PipeWire target to its V4L2 node. A device may link several nodes, including
/// non-capture nodes such as metadata; VIDIOC_QUERYCAP filters capture nodes directly before
/// falling back to negotiated GStreamer caps if multiple capture nodes share one interface.
pub(super) fn node_from_pipewire_target(target: &str, want_color: bool) -> Option<String> {
    pipewire_target_node(target, want_color).map(TargetNode::into_node)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_pipelines_are_valid_sources_but_not_privileged_ones() {
        for source in [
            "v4l2src device=/dev/video0",
            "videotestsrc ! videoconvert",
            "pipewiresrc path=42",
        ] {
            validate_source(source).unwrap();
            assert!(!is_privileged_source(source), "{source}");
        }
        assert!(is_privileged_source("pipewiresrc"));
        assert!(is_privileged_source(" /dev/video0 "));
        assert!(!is_privileged_source("/dev/video"));
    }

    fn node(path: &str, color: bool) -> (String, bool) {
        (path.to_string(), color)
    }

    #[test]
    fn v4l2_cache_reuses_nodes_while_sysfs_is_unchanged() {
        let cache = std::sync::Mutex::new(None);
        let print = vec!["video0|a|81:0|3".to_string()];
        let first = cached_nodes(&cache, print.clone(), || vec![node("/dev/video0", true)]);
        let second = cached_nodes(&cache, print, || panic!("probed again"));
        assert_eq!(first, second);
    }

    #[test]
    fn v4l2_cache_reprobes_when_a_device_changes() {
        let cache = std::sync::Mutex::new(None);
        cached_nodes(&cache, vec!["video0|a|81:0|3".to_string()], || {
            vec![node("/dev/video0", true)]
        });
        let replugged = cached_nodes(&cache, vec!["video0|a|81:0|4".to_string()], || {
            vec![node("/dev/video0", false)]
        });
        assert_eq!(replugged, vec![node("/dev/video0", false)]);
    }

    #[test]
    fn v4l2_cache_never_keeps_an_empty_probe() {
        let cache = std::sync::Mutex::new(None);
        let print = vec!["video0|a|81:0|3".to_string()];
        assert!(cached_nodes(&cache, print.clone(), Vec::new).is_empty());
        let nodes = cached_nodes(&cache, print, || vec![node("/dev/video0", true)]);
        assert_eq!(nodes, vec![node("/dev/video0", true)]);
    }

    mod test_device {
        use gstreamer::{glib, subclass::prelude::*};

        #[derive(Default)]
        pub struct TestDevice;

        #[glib::object_subclass]
        impl ObjectSubclass for TestDevice {
            const NAME: &'static str = "GazeSourceFilterTestDevice";
            type Type = super::TestDevice;
            type ParentType = gstreamer::Device;
        }

        impl ObjectImpl for TestDevice {}
        impl GstObjectImpl for TestDevice {}
        impl DeviceImpl for TestDevice {}
    }

    gstreamer::glib::wrapper! {
        pub struct TestDevice(ObjectSubclass<test_device::TestDevice>)
            @extends gstreamer::Device, gstreamer::Object;
    }

    #[test]
    fn target_cache_keeps_one_answer_per_target() {
        let target = "v4l2_input.test-cache-target_1.0.3";
        let first = target_cache_key(target, false, "/dev/video2", "a|81:2|3");
        remember_target_node(first.clone(), "/dev/video2");
        assert_eq!(cached_target_node(&first).as_deref(), Some("/dev/video2"));

        let replugged = target_cache_key(target, false, "/dev/video2", "a|81:2|4");
        assert_eq!(cached_target_node(&replugged), None);
        remember_target_node(replugged.clone(), "/dev/video4");
        assert_eq!(cached_target_node(&first), None);
        assert_eq!(
            cached_target_node(&replugged).as_deref(),
            Some("/dev/video4")
        );

        let color = target_cache_key(target, true, "/dev/video0", "b|81:0|4");
        assert_eq!(cached_target_node(&color), None);
    }

    #[test]
    fn direct_provider_filter_accepts_only_raw_video_sources() {
        gstreamer::init().unwrap();
        let raw_caps = gstreamer::Caps::builder("video/x-raw").build();
        for (class, caps, expected) in [
            ("Video/Source", "video/x-raw,format=YUY2", true),
            ("Video/Source", "video/x-raw,format=GRAY8", true),
            ("Video/Sink", "video/x-raw,format=YUY2", false),
            ("Audio/Source", "video/x-raw", false),
            ("Video/Source", "image/jpeg", false),
            ("Video/Source", "image/jpeg;video/x-raw", true),
        ] {
            let caps: gstreamer::Caps = caps.parse().unwrap();
            let device: TestDevice = gstreamer::glib::Object::builder()
                .property("device-class", class)
                .property("caps", caps)
                .build();
            assert_eq!(
                is_raw_video_source(device.upcast_ref(), &raw_caps),
                expected
            );
        }
    }

    #[test]
    fn physical_detection_follows_bus_links_instead_of_path_prefixes() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for bus in ["pci", "usb", "platform"] {
            std::fs::create_dir_all(root.join("bus").join(bus)).unwrap();
        }
        for (device, bus, expected) in [
            ("devices/pci0000:00/0000:00:14.0", "pci", true),
            ("devices/platform/soc/usb1/1-1/1-1:1.0", "usb", true),
            ("devices/platform/vivid.0", "platform", false),
            ("devices/platform/soc/22a000000.isp", "platform", true),
            ("devices/platform/INT3472:00", "platform", true),
        ] {
            let device = root.join(device);
            std::fs::create_dir_all(device.join("video4linux/video0")).unwrap();
            symlink(root.join("bus").join(bus), device.join("subsystem")).unwrap();
            if device.ends_with("22a000000.isp") {
                std::fs::create_dir_all(device.join("of_node")).unwrap();
            }
            if device.ends_with("INT3472:00") {
                std::fs::create_dir_all(device.join("firmware_node")).unwrap();
            }
            assert_eq!(has_physical_bus_ancestor(&device), expected);
            assert_eq!(
                has_physical_bus_ancestor(&device.join("video4linux/video0")),
                expected
            );
        }
        let virtual_device = root.join("devices/virtual/video4linux/video10");
        std::fs::create_dir_all(&virtual_device).unwrap();
        assert!(!has_physical_bus_ancestor(&virtual_device));
        assert!(!has_physical_bus_ancestor(&root.join("missing")));
        assert!(!is_physical_node("/dev/video-does-not-exist"));
    }

    #[test]
    fn automatic_selection_skips_virtual_nodes_and_preserves_order() {
        let nodes = || ["/dev/video0", "/dev/video2", "/dev/video4"].map(String::from);
        assert_eq!(
            select_physical_node(nodes(), |node| node != "/dev/video0", false),
            Some("/dev/video2".to_string())
        );
        assert_eq!(select_physical_node(nodes(), |_| false, false), None);
        assert_eq!(select_physical_node(Vec::new(), |_| true, false), None);
    }

    #[test]
    fn the_nonphysical_opt_in_still_prefers_a_physical_node() {
        let nodes = || ["/dev/video0", "/dev/video2", "/dev/video4"].map(String::from);
        assert_eq!(
            select_physical_node(nodes(), |node| node == "/dev/video4", true),
            Some("/dev/video4".to_string())
        );
        assert_eq!(
            select_physical_node(nodes(), |_| false, true),
            Some("/dev/video0".to_string())
        );
        assert_eq!(select_physical_node(Vec::new(), |_| false, true), None);
    }

    #[test]
    fn libcamera_specs_name_a_camera() {
        assert_eq!(
            parse_libcamera_spec("libcamera:\\_SB_.PC00.LNK0"),
            Some("\\_SB_.PC00.LNK0")
        );
        assert_eq!(parse_libcamera_spec("  libcamera: cam1 "), Some("cam1"));
        assert_eq!(parse_libcamera_spec("libcamera:"), None);
        assert_eq!(parse_libcamera_spec("/dev/video0"), None);
    }

    #[test]
    fn pipewire_libcamera_targets_map_back_to_their_camera() {
        let cameras = vec![
            "\\_SB_.PC00.LNK0".to_string(),
            "\\_SB_.PC00.LNK1".to_string(),
        ];
        assert_eq!(
            libcamera_camera_for_target("libcamera_input.__SB_.PC00.LNK1", &cameras),
            Some("\\_SB_.PC00.LNK1")
        );
        assert_eq!(
            libcamera_camera_for_target("libcamera_input.nope", &cameras),
            None
        );
        assert_eq!(
            libcamera_camera_for_target("v4l2_input.pci-0000_00_14.0", &cameras),
            None
        );
        assert_eq!(
            libcamera_camera_for_target("libcamera_input.__SB_.PC00.LNK1.2", &cameras),
            Some("\\_SB_.PC00.LNK1")
        );
        assert_eq!(
            wireplumber_sanitize("/base/i2c@1:cam 0"),
            "_base_i2c_1_cam_0"
        );
        assert_eq!(wireplumber_sanitize("caméra"), "cam__ra");
    }

    #[test]
    fn a_camera_libcamera_stops_listing_counts_as_missing() {
        let detail = "Could not find a camera named '\\_SB_.LNK1'.: \
                      libcamera::CameraMananger::get() returned nullptr";
        assert!(libcamera_camera_missing(detail));
        assert!(libcamera_missing_hint(detail).is_some());
        assert!(libcamera_camera_missing(
            "Could not find a camera for \"pipewiresrc target-object=libcamera_input.x\" in libcamera"
        ));
        assert!(!libcamera_camera_missing(
            "Internal data stream error: not-negotiated"
        ));
        assert!(libcamera_missing_hint("not-negotiated").is_none());
    }

    #[test]
    fn only_pipewire_libcamera_targets_are_libcamera_targets() {
        assert_eq!(
            pipewire_libcamera_target("pipewiresrc target-object=libcamera_input.__SB_.LNK0"),
            Some("libcamera_input.__SB_.LNK0".to_string())
        );
        assert_eq!(
            pipewire_libcamera_target("pipewiresrc target-object=v4l2_input.pci-0000_00_14.0"),
            None
        );
        assert_eq!(pipewire_libcamera_target("libcamera:\\_SB_.LNK0"), None);
        assert_eq!(pipewire_libcamera_target("pipewiresrc"), None);
    }

    #[test]
    fn libcamera_specs_classify_as_libcamerasrc() {
        assert_eq!(
            classify_source("libcamera:\\_SB_.PC00.LNK0", false).unwrap(),
            SourceElement::Element("libcamerasrc camera-name=\"\\\\_SB_.PC00.LNK0\"".into())
        );
        assert!(classify_source("libcamera:", true).is_err());
    }

    #[test]
    fn a_pipewire_target_names_the_udev_path_of_its_node() {
        assert_eq!(
            v4l2_by_path_for_target("v4l2_input.pci-0000_00_14.0-usb-0_7_1.0").as_deref(),
            Some("pci-0000:00:14.0-usb-0:7:1.0")
        );
        // Only V4L2 nodes are linked by path; anything else has no node to fall back to.
        assert_eq!(v4l2_by_path_for_target("alsa_input.pci-0000_00_1f.3"), None);
        assert_eq!(v4l2_by_path_for_target("51"), None);
        assert_eq!(v4l2_by_path_for_target("v4l2_input."), None);
    }

    #[test]
    fn a_deduplicated_pipewire_target_falls_back_to_its_udev_path() {
        let by_path = v4l2_by_path_for_target("v4l2_input.pci-0000_0d_00.4-usb-0_1_1.0.2").unwrap();
        assert_eq!(by_path, "pci-0000:0d:00.4-usb-0:1:1.0.2");
        assert_eq!(
            without_dedup_suffix(&by_path),
            Some("pci-0000:0d:00.4-usb-0:1:1.0")
        );
        assert_eq!(without_dedup_suffix("platform-camera"), None);
        assert_eq!(without_dedup_suffix("pci-0000:0d:00.4-usb-0:1:1.x"), None);
    }

    #[test]
    fn forced_ir_yuy2_follows_the_device_profile_flag() {
        // Both single-node Realtek modules are flagged in ir-profiles/*.toml.
        assert!(requires_forced_ir_yuy2(0x0bda, 0x5767, false));
        assert!(requires_forced_ir_yuy2(0x0bda, 0x58c2, false));

        // The quirk is IR-only, and never applies to unflagged or unknown devices.
        assert!(!requires_forced_ir_yuy2(0x0bda, 0x58c2, true));
        assert!(!requires_forced_ir_yuy2(0x046d, 0x085e, false));
        assert!(!requires_forced_ir_yuy2(0xdead, 0xbeef, false));
    }

    #[test]
    fn configured_sources_leave_ir_empty_when_no_ir_configured() {
        let cameras = CameraConfig {
            rgb: "primary".into(),
            allow_nonphysical_rgb: false,
            allow_untrusted_rgb_writers: false,
            ir: String::new(),
            ir_frame_width: None,
            ir_frame_height: None,
            ir_source_marker: None,
            ir_source_driver: None,
            emitter_enabled: false,
            dark_luma_threshold: 30,
            parallel_capture: "never".to_string(),
            auto_rotate: true,
            fallback: Vec::new(),
        };
        let sources = resolve_configured_sources(&cameras);
        assert_eq!(sources.rgb, "primary".into());
        assert_eq!(sources.ir, "");
        assert_eq!(sources.ir_node, "");
        assert_eq!(
            preferred_capture_source(&cameras),
            ("primary".into(), false)
        );
    }

    #[test]
    fn configured_and_preview_sources_preserve_the_entire_rgb_fallback_list() {
        let mut cameras = cameras_with("primary", "");
        cameras.rgb = CameraSources::Ordered(vec!["usb:046d:081b".into(), "primary".into()]);
        assert_eq!(resolve_configured_sources(&cameras).rgb, cameras.rgb);
        assert_eq!(
            preferred_capture_source(&cameras),
            (cameras.rgb.clone(), false)
        );

        cameras.rgb = CameraSources::Ordered(vec![]);
        cameras.ir = "/dev/video2".into();
        assert!(resolve_configured_sources(&cameras).rgb.is_empty());
        assert_eq!(
            preferred_capture_source(&cameras),
            ("/dev/video2".into(), true)
        );
    }

    #[test]
    fn auto_parallel_capture_accounts_for_every_rgb_fallback() {
        let mut cameras = cameras_with("primary", "/dev/video2");
        cameras.rgb = CameraSources::Ordered(vec!["/dev/video0".into(), "/dev/video2".into()]);
        cameras.parallel_capture = "auto".into();
        assert!(resolve_configured_sources(&cameras).serial_capture);
        cameras.parallel_capture = "always".into();
        assert!(!resolve_configured_sources(&cameras).serial_capture);
    }

    fn cameras_with(rgb: &str, ir: &str) -> CameraConfig {
        CameraConfig {
            rgb: rgb.into(),
            allow_nonphysical_rgb: false,
            allow_untrusted_rgb_writers: false,
            ir: ir.to_string(),
            ir_frame_width: None,
            ir_frame_height: None,
            ir_source_marker: None,
            ir_source_driver: None,
            emitter_enabled: false,
            dark_luma_threshold: 30,
            parallel_capture: "never".to_string(),
            auto_rotate: true,
            fallback: Vec::new(),
        }
    }

    #[test]
    fn two_nodes_on_one_hardware_function_must_capture_one_at_a_time() {
        assert!(functions_must_serialize(
            Some("/sys/devices/pci0000:00/usb1/1-5/1-5:1.0".to_string()),
            Some("/sys/devices/pci0000:00/usb1/1-5/1-5:1.0".to_string()),
        ));
    }

    #[test]
    fn separate_hardware_functions_may_stream_concurrently() {
        assert!(!functions_must_serialize(
            Some("/sys/devices/pci0000:00/usb1/1-5/1-5:1.0".to_string()),
            Some("/sys/devices/pci0000:00/usb1/1-5/1-5:1.2".to_string()),
        ));
    }

    #[test]
    fn an_unreadable_hardware_function_keeps_the_serial_path() {
        let known = || Some("/sys/devices/pci0000:00/usb1/1-5/1-5:1.0".to_string());
        assert!(functions_must_serialize(None, known()));
        assert!(functions_must_serialize(known(), None));
        assert!(functions_must_serialize(None, None));
    }

    #[test]
    fn a_single_node_rgb_ir_module_never_captures_in_parallel() {
        assert!(capture_must_serialize(
            Some("/dev/video0"),
            Some("/dev/video0")
        ));
    }

    #[test]
    fn an_unresolvable_capture_node_falls_back_to_serial() {
        assert!(capture_must_serialize(Some("/dev/video0"), None));
        assert!(capture_must_serialize(None, None));
        assert!(capture_must_serialize(
            Some("/dev/video-absent-rgb"),
            Some("/dev/video-absent-ir")
        ));
    }

    #[test]
    fn a_primary_rgb_source_serializes_against_a_dual_sensor_ir_function() {
        let ir_function = "/sys/devices/pci0000:00/usb1/1-5/1-5:1.0";
        assert!(serialize_for_unresolved_rgb(
            &[ir_function.to_string()],
            Some(ir_function)
        ));
    }

    #[test]
    fn a_primary_rgb_source_streams_beside_an_ir_only_function() {
        assert!(!serialize_for_unresolved_rgb(
            &["/sys/devices/pci0000:00/usb1/1-3/1-3:1.0".to_string()],
            Some("/sys/devices/pci0000:00/usb1/1-5/1-5:1.0")
        ));
    }

    #[test]
    fn a_primary_rgb_source_stays_serial_when_nothing_enumerates() {
        let ir_function = "/sys/devices/pci0000:00/usb1/1-5/1-5:1.0";
        assert!(serialize_for_unresolved_rgb(&[], Some(ir_function)));
        assert!(serialize_for_unresolved_rgb(
            &[ir_function.to_string()],
            None
        ));
        assert!(serialize_for_unresolved_rgb(&[], None));
    }

    #[test]
    fn always_and_never_skip_hardware_detection_entirely() {
        let mut cameras = cameras_with("primary", "/dev/video2");

        cameras.parallel_capture = "never".to_string();
        assert!(resolve_configured_sources(&cameras).serial_capture);

        cameras.parallel_capture = "always".to_string();
        assert!(!resolve_configured_sources(&cameras).serial_capture);
    }

    #[test]
    fn an_unrecognised_capture_mode_stays_serial() {
        let mut cameras = cameras_with("primary", "/dev/video2");
        cameras.parallel_capture = "sometimes".to_string();
        assert!(resolve_configured_sources(&cameras).serial_capture);
    }

    #[test]
    fn configured_sources_resolve_an_ir_device_node() {
        let cameras = CameraConfig {
            rgb: "primary".into(),
            allow_nonphysical_rgb: false,
            allow_untrusted_rgb_writers: false,
            ir: "/dev/video2".to_string(),
            ir_frame_width: None,
            ir_frame_height: None,
            ir_source_marker: None,
            ir_source_driver: None,
            emitter_enabled: true,
            dark_luma_threshold: 30,
            parallel_capture: "never".to_string(),
            auto_rotate: true,
            fallback: Vec::new(),
        };
        let sources = resolve_configured_sources(&cameras);
        assert_eq!(sources.rgb, "primary".into());
        assert_eq!(sources.ir, "/dev/video2");
        assert_eq!(sources.ir_node, "/dev/video2");
    }

    #[test]
    fn preferred_capture_source_falls_back_to_ir_when_rgb_is_unset() {
        let cameras = CameraConfig {
            rgb: "".into(),
            allow_nonphysical_rgb: false,
            allow_untrusted_rgb_writers: false,
            ir: "/dev/video2".to_string(),
            ir_frame_width: None,
            ir_frame_height: None,
            ir_source_marker: None,
            ir_source_driver: None,
            emitter_enabled: true,
            dark_luma_threshold: 30,
            parallel_capture: "never".to_string(),
            auto_rotate: true,
            fallback: Vec::new(),
        };
        assert_eq!(
            preferred_capture_source(&cameras),
            ("/dev/video2".into(), true)
        );
    }

    #[test]
    fn classify_source_maps_every_supported_form() {
        assert_eq!(
            classify_source("primary", true).unwrap(),
            SourceElement::Element("pipewiresrc".to_string())
        );
        assert_eq!(
            classify_source("/dev/video0", true).unwrap(),
            SourceElement::Element("v4l2src device=/dev/video0".to_string())
        );
        assert_eq!(
            classify_source("/dev/video2", false).unwrap(),
            SourceElement::Element("v4l2src device=/dev/video2".to_string())
        );
        assert_eq!(
            classify_source("usb:046d:085e", true).unwrap(),
            SourceElement::ResolveUsb {
                vid: 0x046d,
                pid: 0x085e,
                want_color: true,
            }
        );
        assert_eq!(
            classify_source("usb:046d:085e", false).unwrap(),
            SourceElement::ResolveUsb {
                vid: 0x046d,
                pid: 0x085e,
                want_color: false,
            }
        );
        assert_eq!(
            classify_source("v4l2src device=/dev/video0", true).unwrap(),
            SourceElement::Element("v4l2src device=/dev/video0".to_string())
        );
    }

    #[test]
    fn classify_source_rejects_malformed_values() {
        assert!(classify_source("", true).is_err());
        assert!(classify_source("/dev/video", true).is_err());
        assert!(classify_source("/dev/video2 ! fakesink", true).is_err());
        assert!(classify_source("usb:046d", true).is_err());
        assert!(classify_source("usb:zzzz:085e", true).is_err());
    }

    #[test]
    fn parse_usb_spec_reads_hex_vid_pid() {
        assert_eq!(parse_usb_spec("usb:046d:085e"), Some((0x046d, 0x085e)));
        assert_eq!(parse_usb_spec("usb:04F2:B67C"), Some((0x04f2, 0xb67c)));
        assert_eq!(parse_usb_spec("pci:046d:085e"), None);
        assert_eq!(parse_usb_spec("usb:046d"), None);
        assert_eq!(parse_usb_spec("usb:zzzz:085e"), None);
        assert_eq!(parse_usb_spec("primary"), None);
    }

    #[test]
    fn only_listed_cameras_stream_ir_as_nv12() {
        assert!(is_nv12_ir_camera((0x413c, 0xc015)));
        assert!(!is_nv12_ir_camera((0x413c, 0xc016)));
        assert!(!is_nv12_ir_camera((0x046d, 0x085e)));
    }

    #[test]
    fn select_usb_node_disambiguates_color_and_mono() {
        // Brio-style single-function UVC: one VID:PID exposes a color node and a
        // mono IR node. Also a second, color-only device.
        let nodes = vec![
            VideoNodeInfo {
                node: "/dev/video0".to_string(),
                vid: 0x046d,
                pid: 0x085e,
                is_color: true,
            },
            VideoNodeInfo {
                node: "/dev/video2".to_string(),
                vid: 0x046d,
                pid: 0x085e,
                is_color: false,
            },
            VideoNodeInfo {
                node: "/dev/video4".to_string(),
                vid: 0x1234,
                pid: 0x5678,
                is_color: true,
            },
        ];
        assert_eq!(
            select_usb_node(&nodes, 0x046d, 0x085e, true),
            Some("/dev/video0".to_string())
        );
        assert_eq!(
            select_usb_node(&nodes, 0x046d, 0x085e, false),
            Some("/dev/video2".to_string())
        );
        // No mono node on a color-only device, and unknown ids resolve to nothing.
        assert_eq!(select_usb_node(&nodes, 0x1234, 0x5678, false), None);
        assert_eq!(select_usb_node(&nodes, 0xdead, 0xbeef, true), None);
    }

    #[test]
    fn select_usb_node_prefers_lowest_numbered_node() {
        let nodes = vec![
            VideoNodeInfo {
                node: "/dev/video10".to_string(),
                vid: 0x046d,
                pid: 0x085e,
                is_color: true,
            },
            VideoNodeInfo {
                node: "/dev/video2".to_string(),
                vid: 0x046d,
                pid: 0x085e,
                is_color: true,
            },
        ];
        assert_eq!(
            select_usb_node(&nodes, 0x046d, 0x085e, true),
            Some("/dev/video2".to_string())
        );
    }

    #[test]
    fn select_usb_node_reuses_single_node_for_known_ir_profile() {
        let nodes = vec![VideoNodeInfo {
            node: "/dev/video6".to_string(),
            vid: 0x0bda,
            pid: 0x58c2,
            is_color: true,
        }];

        assert_eq!(
            select_usb_node(&nodes, 0x0bda, 0x58c2, false),
            Some("/dev/video6".to_string())
        );
    }

    #[test]
    fn configured_sources_leave_the_node_empty_for_a_pipewire_ir_source() {
        let cameras = CameraConfig {
            rgb: "primary".into(),
            allow_nonphysical_rgb: false,
            allow_untrusted_rgb_writers: false,
            ir: "pipewiresrc target-object=device-name".to_string(),
            ir_frame_width: None,
            ir_frame_height: None,
            ir_source_marker: None,
            ir_source_driver: None,
            emitter_enabled: true,
            dark_luma_threshold: 30,
            parallel_capture: "auto".to_string(),
            auto_rotate: true,
            fallback: Vec::new(),
        };
        let sources = resolve_configured_sources(&cameras);
        assert_eq!(sources.ir, "pipewiresrc target-object=device-name");
        assert_eq!(sources.ir_node, "");
        assert!(
            sources.serial_capture,
            "an unresolvable node must keep the safe serial capture path"
        );
    }

    #[test]
    fn privileged_capture_keeps_canonical_kernel_nodes() {
        assert_eq!(
            resolve_privileged_node("/dev/video0", true, false),
            Some("/dev/video0".to_string())
        );
        assert_eq!(
            resolve_privileged_node("  /dev/video2  ", false, false),
            Some("/dev/video2".to_string())
        );
    }

    #[test]
    fn privileged_capture_rejects_untrusted_or_malformed_sources() {
        for source in [
            "",
            "videotestsrc num-buffers=2",
            "v4l2src device=/dev/video0",
            "/dev/video",
            "/dev/video2 ! fakesink",
            "/dev/videoX",
            "usb:046d",
            "usb:zzzz:085e",
            "pipewiresrc fd=7",
            "pipewiresrcfoo",
            "pipewiresrc target-object=",
        ] {
            assert_eq!(
                resolve_privileged_node(source, true, false),
                None,
                "{source:?} must not resolve for privileged capture"
            );
        }
    }

    #[test]
    fn only_unplugged_v4l2_cameras_count_as_disconnected() {
        assert!(camera_disconnected("/dev/video9999", false, false));
        assert!(camera_disconnected(
            "pipewiresrc target-object=v4l2_input.pci-0000_ff_1f.7-usb-0_9.9.9_1.0.3",
            false,
            false
        ));
        assert!(camera_disconnected("usb:ffff:ffff", false, false));
        for source in [
            "videotestsrc num-buffers=2",
            "pipewiresrc target-object=alsa_input.pci-0000_00_1f.3",
            "pipewiresrc target-object=51",
            "/dev/videofoo",
            "",
        ] {
            assert!(!camera_disconnected(source, false, false), "{source:?}");
        }
    }

    #[test]
    fn a_usb_camera_is_only_absent_when_the_kernel_lists_no_such_device() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let file = root.join("not-a-directory");
        std::fs::write(&file, "").unwrap();

        assert!(!usb_camera_present(root, 0xffff, 0xffff));
        assert!(!usb_camera_present(&root.join("missing"), 0xffff, 0xffff));
        assert!(usb_camera_present(&file, 0xffff, 0xffff));
    }

    #[test]
    fn libcamera_fallback_only_covers_primary_color_capture() {
        assert!(libcamera_fallback_applies("primary", true, None));
        assert!(libcamera_fallback_applies("  primary ", true, None));
        assert!(!libcamera_fallback_applies("primary", false, None));
        for source in [
            "/dev/video0",
            "usb:046d:085e",
            "pipewiresrc",
            "pipewiresrc target-object=device-name",
            "videotestsrc",
            "libcamerasrc",
        ] {
            assert!(
                !libcamera_fallback_applies(source, true, None),
                "{source:?} must keep its own failure"
            );
        }
    }

    #[test]
    fn libcamera_negotiation_failures_point_at_the_software_isp() {
        let hint = libcamera_negotiation_hint(
            "Internal data stream error.: streaming stopped, reason not-negotiated (-4)",
        )
        .expect("not-negotiated gets a hint");
        assert!(hint.contains("Failed to fork"));
        assert!(
            libcamera_negotiation_hint("Failed to configure camera: Invalid argument").is_none()
        );
    }

    #[test]
    fn libcamera_fallback_skips_nodes_that_are_not_media_controller_only() {
        assert!(!libcamera_fallback_applies(
            "primary",
            true,
            Some("/dev/video-gaze-test-missing")
        ));
    }

    #[test]
    fn the_querycap_struct_matches_the_kernel_layout() {
        assert_eq!(std::mem::size_of::<V4l2Capability>(), 104);
    }

    #[test]
    fn device_caps_are_used_only_when_the_driver_reports_them() {
        let mc_only = V4L2_CAP_IO_MC | 0x1;
        assert_eq!(
            effective_device_caps(V4L2_CAP_DEVICE_CAPS | 0x1, mc_only),
            mc_only
        );
        assert_eq!(effective_device_caps(0x1, mc_only), 0x1);
    }

    #[test]
    fn libcamera_camera_names_survive_pipeline_parsing() {
        assert_eq!(
            libcamera_source_element("\\_SB_.LNK1"),
            "libcamerasrc camera-name=\"\\\\_SB_.LNK1\""
        );
        assert_eq!(
            libcamera_source_element("a \"b\""),
            "libcamerasrc camera-name=\"a \\\"b\\\"\""
        );
    }

    #[test]
    fn a_virtual_node_without_a_bridge_marker_stays_refused() {
        let node = tempfile::NamedTempFile::new().unwrap();
        let result = check_trusted_node(
            node.path().to_str().unwrap(),
            None,
            NonphysicalRgbOptIn::default(),
        );
        let err = result.unwrap_err();
        assert!(
            err.to_string().contains("not a physical camera"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn a_missing_node_is_refused_as_disconnected() {
        let missing = "/dev/video-gaze-test-missing";
        for opt_in in [
            NonphysicalRgbOptIn::default(),
            NonphysicalRgbOptIn {
                enabled: true,
                allow_untrusted_writers: true,
            },
        ] {
            let err = check_trusted_node(missing, None, opt_in).unwrap_err();
            assert!(
                err.to_string().contains("is not connected"),
                "unexpected error: {err:#}"
            );
        }
    }

    #[test]
    fn the_nonphysical_opt_in_gates_untrusted_writers_separately() {
        use std::os::unix::fs::PermissionsExt;
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666)).unwrap();
        let node = path.to_str().unwrap();
        let nonphysical = NonphysicalRgbOptIn {
            enabled: true,
            allow_untrusted_writers: false,
        };
        let refused = check_trusted_node(node, None, nonphysical);
        let accepted = check_trusted_node(
            node,
            None,
            NonphysicalRgbOptIn {
                enabled: true,
                allow_untrusted_writers: true,
            },
        );
        let err = refused.unwrap_err();
        assert!(
            err.to_string().contains("writable by unprivileged users"),
            "unexpected error: {err:#}"
        );
        accepted.expect("the writer opt-in accepts a world-writable virtual node");
    }

    #[test]
    fn acl_write_detection_covers_named_entries_only() {
        fn entry(tag: u16, perm: u16) -> [u8; 8] {
            let mut entry = [0u8; 8];
            entry[0..2].copy_from_slice(&tag.to_le_bytes());
            entry[2..4].copy_from_slice(&perm.to_le_bytes());
            entry[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
            entry
        }
        let blob = |entries: &[[u8; 8]]| {
            let mut blob = vec![2u8, 0, 0, 0];
            for entry in entries {
                blob.extend_from_slice(entry);
            }
            blob
        };
        // Owning user, owning group, mask, and other entries mirror the mode bits and
        // are not untrusted access.
        assert!(!acl_xattr_grants_named_write(&blob(&[
            entry(0x01, 0x6),
            entry(0x04, 0x6),
            entry(0x10, 0x6),
            entry(0x20, 0x4),
        ])));
        // A named user or group with write (for example the uaccess seat user) is.
        assert!(acl_xattr_grants_named_write(&blob(&[
            entry(0x01, 0x6),
            entry(0x02, 0x6),
            entry(0x10, 0x6),
        ])));
        assert!(acl_xattr_grants_named_write(&blob(&[
            entry(0x01, 0x6),
            entry(0x08, 0x2),
            entry(0x10, 0x6),
        ])));
        // Named entries are limited by the mask.
        assert!(!acl_xattr_grants_named_write(&blob(&[
            entry(0x01, 0x6),
            entry(0x02, 0x6),
            entry(0x10, 0x4),
        ])));
        // Without a mask entry, named permissions apply directly.
        assert!(acl_xattr_grants_named_write(&blob(&[
            entry(0x01, 0x6),
            entry(0x02, 0x2),
        ])));
        assert!(!acl_xattr_grants_named_write(&blob(&[
            entry(0x02, 0x5),
            entry(0x10, 0x6),
        ])));
        assert!(!acl_xattr_grants_named_write(&[2, 0, 0, 0]));
        assert!(!acl_xattr_grants_named_write(&[2, 0, 0]));
    }

    #[test]
    fn select_capture_nodes_drops_metadata_siblings() {
        let siblings = vec!["/dev/video2".to_string(), "/dev/video3".to_string()];
        let selected = select_capture_nodes(&siblings, |node| node == "/dev/video2");
        assert_eq!(selected, vec!["/dev/video2".to_string()]);
    }

    fn nodes(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn a_lone_node_is_exact_without_probing() {
        let picked = pick_target_node(
            &nodes(&["/dev/video0"]),
            |_| panic!("no capture probe for a lone node"),
            || panic!("no caps probe for a lone node"),
        );
        assert_eq!(picked, Some(TargetNode::Exact("/dev/video0".into())));
    }

    #[test]
    fn a_lone_capture_node_beside_metadata_is_exact() {
        let picked = pick_target_node(
            &nodes(&["/dev/video2", "/dev/video3"]),
            |node| node == "/dev/video2",
            || panic!("no caps probe for a lone capture node"),
        );
        assert_eq!(picked, Some(TargetNode::Exact("/dev/video2".into())));
    }

    #[test]
    fn several_capture_nodes_pick_by_color_as_a_guess() {
        let picked = pick_target_node(
            &nodes(&["/dev/video0", "/dev/video1", "/dev/video2"]),
            |node| node != "/dev/video1",
            || nodes(&["/dev/video1", "/dev/video2"]),
        );
        assert_eq!(picked, Some(TargetNode::Guess("/dev/video2".into())));
    }

    #[test]
    fn unprobeable_nodes_fall_back_to_the_first_as_a_guess() {
        let picked = pick_target_node(&nodes(&["/dev/video4", "/dev/video5"]), |_| false, Vec::new);
        assert_eq!(picked, Some(TargetNode::Guess("/dev/video4".into())));
    }

    #[test]
    fn no_nodes_pick_nothing() {
        assert_eq!(
            pick_target_node(&[], |_| panic!("no probe"), || panic!("no probe")),
            None
        );
    }
}
