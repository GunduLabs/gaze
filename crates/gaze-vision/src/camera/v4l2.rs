// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs::OpenOptions;
use std::mem::ManuallyDrop;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

use opencv::core::Mat;
use opencv::prelude::*;
use tracing::{debug, warn};

use super::source::{V4L2_CAP_IO_MC, V4L2_CAP_VIDEO_CAPTURE, query_fd_device_caps};
use super::{CAPTURE_FRAME_HEIGHT, FramePoll};

const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_MEMORY_MMAP: u32 = 1;
const V4L2_BUF_FLAG_ERROR: u32 = 0x0040;
const V4L2_CAP_STREAMING: u32 = 0x0400_0000;
const V4L2_PIX_FMT_GREY: u32 = u32::from_le_bytes(*b"GREY");
const V4L2_PIX_FMT_NV12: u32 = u32::from_le_bytes(*b"NV12");
const IR_PIXEL_FORMATS: [u32; 2] = [V4L2_PIX_FMT_GREY, V4L2_PIX_FMT_NV12];
const GREYSCALE_FOURCC_PREFIXES: [&str; 8] =
    ["GREY", "Y04", "Y06", "Y8I", "Y10", "Y12", "Y14", "Y16"];
const V4L2_MMAP_BUFFER_COUNT: u32 = 4;
const V4L2_FRMSIZE_TYPE_DISCRETE: u32 = 1;
const V4L2_FRMIVAL_TYPE_DISCRETE: u32 = 1;
const V4L2_COLORSPACE_JPEG: u32 = 7;
const V4L2_QUANTIZATION_DEFAULT: u32 = 0;
const V4L2_QUANTIZATION_FULL_RANGE: u32 = 1;
const DIRECT_CAPTURE_SUPPORTED: bool = cfg!(all(
    target_pointer_width = "64",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "loongarch64"
    )
));

mod ioctl {
    use super::*;

    nix::ioctl_readwrite!(enum_fmt, b'V', 2, V4l2FmtDesc);
    nix::ioctl_readwrite!(g_fmt, b'V', 4, V4l2Format);
    nix::ioctl_readwrite!(s_fmt, b'V', 5, V4l2Format);
    nix::ioctl_readwrite!(reqbufs, b'V', 8, V4l2RequestBuffers);
    nix::ioctl_readwrite!(querybuf, b'V', 9, V4l2Buffer);
    nix::ioctl_readwrite!(qbuf, b'V', 15, V4l2Buffer);
    nix::ioctl_readwrite!(dqbuf, b'V', 17, V4l2Buffer);
    nix::ioctl_write_ptr!(streamon, b'V', 18, u32);
    nix::ioctl_write_ptr!(streamoff, b'V', 19, u32);
    nix::ioctl_readwrite!(g_parm, b'V', 21, V4l2StreamParm);
    nix::ioctl_readwrite!(s_parm, b'V', 22, V4l2StreamParm);
    nix::ioctl_readwrite!(cropcap, b'V', 58, V4l2CropCap);
    nix::ioctl_readwrite!(enum_framesizes, b'V', 74, V4l2FrmSizeEnum);
    nix::ioctl_readwrite!(enum_frameintervals, b'V', 75, V4l2FrmIvalEnum);
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2FmtDesc {
    index: u32,
    type_: u32,
    flags: u32,
    description: [u8; 32],
    pixelformat: u32,
    mbus_code: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
union V4l2FormatUnion {
    pix: ManuallyDrop<V4l2PixFormat>,
    raw_data: [u8; 200],
    _align: *mut libc::c_void,
}

#[repr(C)]
struct V4l2Format {
    type_: u32,
    fmt: V4l2FormatUnion,
}

impl Default for V4l2Format {
    fn default() -> Self {
        Self {
            type_: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            fmt: V4l2FormatUnion { raw_data: [0; 200] },
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2Fract {
    numerator: u32,
    denominator: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2Rect {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2CropCap {
    type_: u32,
    bounds: V4l2Rect,
    defrect: V4l2Rect,
    pixelaspect: V4l2Fract,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2FrmSizeEnum {
    index: u32,
    pixel_format: u32,
    type_: u32,
    size: [u32; 6],
    reserved: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2FrmIvalEnum {
    index: u32,
    pixel_format: u32,
    width: u32,
    height: u32,
    type_: u32,
    interval: [V4l2Fract; 3],
    reserved: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2CaptureParm {
    capability: u32,
    capturemode: u32,
    timeperframe: V4l2Fract,
    extendedmode: u32,
    readbuffers: u32,
    reserved: [u32; 4],
}

#[repr(C)]
union V4l2StreamParmUnion {
    capture: ManuallyDrop<V4l2CaptureParm>,
    raw_data: [u8; 200],
}

#[repr(C)]
struct V4l2StreamParm {
    type_: u32,
    parm: V4l2StreamParmUnion,
}

impl Default for V4l2StreamParm {
    fn default() -> Self {
        Self {
            type_: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            parm: V4l2StreamParmUnion { raw_data: [0; 200] },
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2RequestBuffers {
    count: u32,
    type_: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct V4l2Timecode {
    type_: u32,
    flags: u32,
    frames: u8,
    seconds: u8,
    minutes: u8,
    hours: u8,
    userbits: [u8; 4],
}

#[repr(C)]
union V4l2BufferM {
    offset: u32,
    userptr: libc::c_ulong,
    fd: i32,
}

#[repr(C)]
struct V4l2Buffer {
    index: u32,
    type_: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: libc::timeval,
    timecode: V4l2Timecode,
    sequence: u32,
    memory: u32,
    m: V4l2BufferM,
    length: u32,
    reserved2: u32,
    request_fd: i32,
}

impl Default for V4l2Buffer {
    fn default() -> Self {
        // Zero-initializing matches `memset(&buf, 0, sizeof(buf))` in C V4L2 callers.
        unsafe { std::mem::zeroed() }
    }
}

fn xioctl(mut call: impl FnMut() -> nix::Result<libc::c_int>) -> std::io::Result<()> {
    loop {
        match call() {
            Ok(_) => return Ok(()),
            Err(nix::errno::Errno::EINTR) => continue,
            Err(err) => return Err(err.into()),
        }
    }
}

struct MmapBuffer {
    ptr: *mut libc::c_void,
    len: usize,
}

// Kernel-owned V4L2 mmap pages remain valid across thread moves until `munmap` in `Drop`,
// and only `V4l2IrCamera` accesses a dequeued buffer exclusively.
unsafe impl Send for MmapBuffer {}

impl MmapBuffer {
    fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr as *const u8, self.len) }
    }
}

impl Drop for MmapBuffer {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            unsafe {
                libc::munmap(self.ptr, self.len);
            }
        }
    }
}

fn format_fourcc(fourcc: u32) -> String {
    let bytes = fourcc.to_le_bytes();
    if bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        format!("0x{fourcc:08x}")
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct MisroutedIrNode {
    pub formats: Vec<String>,
    pub greyscale_node: String,
}

pub fn misrouted_ir_node(node: &str) -> Option<MisroutedIrNode> {
    if gaze_core::ir::devices::usb_ids_of(node).is_none()
        || super::node_requires_forced_ir_yuy2(node, false)
    {
        return None;
    }
    let formats = node_pixel_formats(node)?;
    if formats.is_empty() || offers_greyscale(&formats) {
        return None;
    }
    let device = usb_device_of(node)?;
    let mut nodes: Vec<String> = std::fs::read_dir("/sys/class/video4linux")
        .ok()?
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with("video"))
        .map(|name| format!("/dev/{name}"))
        .collect();
    nodes.sort_by_key(|node| super::video_node_index(node).unwrap_or(u32::MAX));
    let greyscale_node =
        greyscale_sibling(node, &device, &nodes, usb_device_of, node_pixel_formats)?;
    Some(MisroutedIrNode {
        formats,
        greyscale_node,
    })
}

fn usb_device_of(node: &str) -> Option<String> {
    let function = gaze_core::ir::devices::camera_function_of(node)?;
    Some(function.rsplit_once('/')?.0.to_string())
}

fn greyscale_sibling(
    node: &str,
    device: &str,
    nodes: &[String],
    device_of: impl Fn(&str) -> Option<String>,
    formats_of: impl Fn(&str) -> Option<Vec<String>>,
) -> Option<String> {
    nodes
        .iter()
        .filter(|candidate| candidate.as_str() != node)
        .filter(|candidate| device_of(candidate).is_some_and(|other| other == device))
        .find(|candidate| formats_of(candidate).is_some_and(|formats| offers_greyscale(&formats)))
        .cloned()
}

fn node_pixel_formats(node: &str) -> Option<Vec<String>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(node)
        .ok()?;
    let fd = file.as_raw_fd();
    let mut formats = Vec::new();
    for index in 0u32.. {
        let mut desc = V4l2FmtDesc {
            index,
            type_: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            ..Default::default()
        };
        if xioctl(|| unsafe { ioctl::enum_fmt(fd, &mut desc) }).is_err() {
            break;
        }
        formats.push(format_fourcc(desc.pixelformat).trim_end().to_string());
    }
    Some(formats)
}

fn offers_greyscale(formats: &[impl AsRef<str>]) -> bool {
    formats.iter().any(|format| {
        GREYSCALE_FOURCC_PREFIXES
            .iter()
            .any(|prefix| format.as_ref().starts_with(prefix))
    })
}

fn frame_size_of(entry: &V4l2FrmSizeEnum) -> (u32, u32) {
    if entry.type_ == V4L2_FRMSIZE_TYPE_DISCRETE {
        (entry.size[0], entry.size[1])
    } else {
        (entry.size[1], entry.size[4])
    }
}

fn is_shorter_interval(a: V4l2Fract, b: V4l2Fract) -> bool {
    u64::from(a.numerator) * u64::from(b.denominator)
        < u64::from(b.numerator) * u64::from(a.denominator)
}

fn offered_pixel_formats(fd: i32) -> Vec<u32> {
    let mut formats = Vec::new();
    for index in 0u32.. {
        let mut desc = V4l2FmtDesc {
            index,
            type_: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            ..Default::default()
        };
        if xioctl(|| unsafe { ioctl::enum_fmt(fd, &mut desc) }).is_err() {
            break;
        }
        formats.push(desc.pixelformat);
    }
    formats
}

fn preferred_ir_pixel_format(offered: &[u32]) -> u32 {
    IR_PIXEL_FORMATS
        .into_iter()
        .find(|format| offered.contains(format))
        .unwrap_or(V4L2_PIX_FMT_GREY)
}

fn largest_frame_size(fd: i32, pixel_format: u32) -> Option<(u32, u32)> {
    let mut largest = None;
    for index in 0u32.. {
        let mut entry = V4l2FrmSizeEnum {
            index,
            pixel_format,
            ..Default::default()
        };
        if xioctl(|| unsafe { ioctl::enum_framesizes(fd, &mut entry) }).is_err() {
            break;
        }
        largest = largest.max(Some(frame_size_of(&entry)));
        if entry.type_ != V4L2_FRMSIZE_TYPE_DISCRETE {
            break;
        }
    }
    largest
}

fn shortest_frame_interval(
    fd: i32,
    pixel_format: u32,
    width: u32,
    height: u32,
) -> Option<V4l2Fract> {
    let mut shortest: Option<V4l2Fract> = None;
    for index in 0u32.. {
        let mut entry = V4l2FrmIvalEnum {
            index,
            pixel_format,
            width,
            height,
            ..Default::default()
        };
        if xioctl(|| unsafe { ioctl::enum_frameintervals(fd, &mut entry) }).is_err() {
            break;
        }
        let interval = entry.interval[0];
        if interval.numerator > 0
            && interval.denominator > 0
            && shortest.is_none_or(|current| is_shorter_interval(interval, current))
        {
            shortest = Some(interval);
        }
        if entry.type_ != V4L2_FRMIVAL_TYPE_DISCRETE {
            break;
        }
    }
    shortest
}

fn grey_levels(pix: &V4l2PixFormat) -> [u8; 256] {
    let full_range = pix.quantization == V4L2_QUANTIZATION_FULL_RANGE
        || (pix.quantization == V4L2_QUANTIZATION_DEFAULT
            && pix.colorspace == V4L2_COLORSPACE_JPEG);
    std::array::from_fn(|v| {
        if full_range {
            v as u8
        } else {
            let scaled = (v as u32).saturating_sub(16) * 255;
            ((scaled + 109) / 219).min(255) as u8
        }
    })
}

fn ensure_grey_layout(
    src: &[u8],
    width: usize,
    height: usize,
    bytesperline: usize,
) -> anyhow::Result<()> {
    anyhow::ensure!(width > 0 && height > 0, "Empty GREY video frame");
    anyhow::ensure!(
        bytesperline >= width,
        "GREY bytesperline ({bytesperline}) is smaller than frame width ({width})"
    );
    let required = bytesperline
        .checked_mul(height)
        .ok_or_else(|| anyhow::anyhow!("GREY frame size overflow"))?;
    anyhow::ensure!(
        src.len() >= required,
        "GREY frame buffer ({} bytes) is smaller than declared frame ({required} bytes)",
        src.len()
    );
    Ok(())
}

/// Computes mean pixel luma directly from a planar 8-bit `GREY` buffer without allocating a
/// 3-channel OpenCV `Mat`. Because [`grey_to_mirrored_bgr_mat`] broadcasts `B = G = R = v`,
/// BT.601 luma `(29*v + 150*v + 77*v) >> 8 == v` equals the average raw `GREY` byte value.
fn grey_mean_luma(
    src: &[u8],
    width: usize,
    height: usize,
    bytesperline: usize,
    levels: &[u8; 256],
) -> anyhow::Result<u8> {
    ensure_grey_layout(src, width, height, bytesperline)?;

    let mut sum: u64 = 0;
    for y in 0..height {
        let row_start = y * bytesperline;
        let src_row = &src[row_start..row_start + width];
        sum += src_row
            .iter()
            .map(|&v| u64::from(levels[usize::from(v)]))
            .sum::<u64>();
    }
    let pixel_count = (width * height) as u64;
    Ok((sum / pixel_count) as u8)
}

pub(super) enum IrSamplePoll {
    Lit(Mat, u8),
    Dark(u8),
    Timeout,
    Ended,
}

/// Converts a planar 8-bit `GREY` frame directly into a horizontally mirrored packed
/// 8-bit 3-channel BGR `Mat` (`[v, v, v]`), matching GStreamer + OpenCV's orientation.
pub(super) fn grey_to_mirrored_bgr_mat(
    src: &[u8],
    width: usize,
    height: usize,
    bytesperline: usize,
    levels: &[u8; 256],
) -> anyhow::Result<Mat> {
    ensure_grey_layout(src, width, height, bytesperline)?;

    let cols = i32::try_from(width)?;
    let rows = i32::try_from(height)?;
    let mut mat = Mat::new_rows_cols_with_default(
        rows,
        cols,
        opencv::core::CV_8UC3,
        opencv::core::Scalar::all(0.0),
    )?;
    let dst = mat.data_bytes_mut()?;
    let dst_row_bytes = width
        .checked_mul(3)
        .ok_or_else(|| anyhow::anyhow!("BGR row size overflow"))?;
    anyhow::ensure!(
        dst.len() == dst_row_bytes * height,
        "unexpected BGR Mat buffer size"
    );

    for (y, dst_row) in dst.chunks_exact_mut(dst_row_bytes).enumerate() {
        let row_start = y * bytesperline;
        let src_row = &src[row_start..row_start + width];
        for (dst_pixel, &v) in dst_row
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(src_row.iter().rev())
        {
            let v = levels[usize::from(v)];
            dst_pixel[0] = v;
            dst_pixel[1] = v;
            dst_pixel[2] = v;
        }
    }

    Ok(mat)
}

fn grey_capture_frame(
    src: &[u8],
    width: usize,
    height: usize,
    bytesperline: usize,
    levels: &[u8; 256],
) -> anyhow::Result<Mat> {
    let target_height = CAPTURE_FRAME_HEIGHT as usize;
    if height == target_height {
        return grey_to_mirrored_bgr_mat(src, width, height, bytesperline, levels);
    }
    ensure_grey_layout(src, width, height, bytesperline)?;
    let target_width = width
        .checked_mul(target_height)
        .map(|scaled| (scaled + height / 2) / height)
        .ok_or_else(|| anyhow::anyhow!("GREY frame size overflow"))?;
    anyhow::ensure!(target_width > 0, "GREY frame is too narrow to scale");

    let grey = unsafe {
        Mat::new_rows_cols_with_data_unsafe(
            i32::try_from(height)?,
            i32::try_from(width)?,
            opencv::core::CV_8UC1,
            src.as_ptr() as *mut libc::c_void,
            bytesperline,
        )?
    };
    let mut scaled = Mat::default();
    opencv::imgproc::resize(
        &grey,
        &mut scaled,
        opencv::core::Size::new(i32::try_from(target_width)?, CAPTURE_FRAME_HEIGHT),
        0.0,
        0.0,
        opencv::imgproc::INTER_LINEAR,
    )?;
    grey_to_mirrored_bgr_mat(
        scaled.data_bytes()?,
        target_width,
        target_height,
        target_width,
        levels,
    )
}

pub(super) struct V4l2IrCamera {
    // Field order matters as a safety backstop: unmap buffers before closing `file`.
    buffers: Vec<MmapBuffer>,
    file: std::fs::File,
    node: String,
    width: u32,
    height: u32,
    pixel_format: u32,
    bytesperline: usize,
    levels: Box<[u8; 256]>,
    fps: f64,
    streaming: bool,
    dropped_frame_logged: bool,
}

impl Drop for V4l2IrCamera {
    fn drop(&mut self) {
        if self.streaming {
            let buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            let _ = xioctl(|| unsafe { ioctl::streamoff(self.file.as_raw_fd(), &buf_type) });
            self.streaming = false;
        }
        self.buffers.clear();
    }
}

impl V4l2IrCamera {
    fn query_device_caps(fd: i32) -> std::io::Result<u32> {
        let mut caps = 0;
        xioctl(|| {
            query_fd_device_caps(fd).map(|value| {
                caps = value;
                0
            })
        })?;
        Ok(caps)
    }

    pub(super) fn open(node: &str, requested_size: Option<(u32, u32)>) -> anyhow::Result<Self> {
        anyhow::ensure!(
            DIRECT_CAPTURE_SUPPORTED,
            "direct V4L2 capture is not supported on this architecture"
        );
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(node)?;
        let fd = file.as_raw_fd();
        let caps = Self::query_device_caps(fd).map_err(|err| {
            anyhow::anyhow!("failed to query V4L2 capabilities for {node}: {err}")
        })?;
        anyhow::ensure!(
            caps & V4L2_CAP_IO_MC == 0,
            "{node} requires media-controller configuration"
        );
        anyhow::ensure!(
            caps & V4L2_CAP_VIDEO_CAPTURE != 0 && caps & V4L2_CAP_STREAMING != 0,
            "{node} does not support V4L2 streaming video capture"
        );

        let mut fmt = V4l2Format::default();
        xioctl(|| unsafe { ioctl::g_fmt(fd, &mut fmt) })?;
        let pixel_format = preferred_ir_pixel_format(&offered_pixel_formats(fd));
        let mut desired = unsafe { *fmt.fmt.pix };
        desired.pixelformat = pixel_format;
        if let Some((w, h)) = requested_size.or_else(|| largest_frame_size(fd, pixel_format)) {
            desired.width = w;
            desired.height = h;
        }
        fmt.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        fmt.fmt.pix = ManuallyDrop::new(desired);
        xioctl(|| unsafe { ioctl::s_fmt(fd, &mut fmt) }).map_err(|err| {
            if err.raw_os_error() == Some(libc::EBUSY) {
                anyhow::anyhow!("Device '{node}' is busy (EBUSY)")
            } else {
                anyhow::anyhow!("VIDIOC_S_FMT failed on {node}: {err}")
            }
        })?;

        let pix = unsafe { *fmt.fmt.pix };
        anyhow::ensure!(
            pix.pixelformat == pixel_format,
            "{node} uses pixel format {}, not {}",
            format_fourcc(pix.pixelformat),
            format_fourcc(pixel_format)
        );
        anyhow::ensure!(
            pix.width > 0 && pix.height > 0,
            "{node} reported empty dimensions {}x{}",
            pix.width,
            pix.height
        );
        if let Some((req_w, req_h)) = requested_size {
            anyhow::ensure!(
                pix.width == req_w && pix.height == req_h,
                "{node} negotiated {}x{} instead of requested {req_w}x{req_h}",
                pix.width,
                pix.height
            );
        }

        let mut cropcap = V4l2CropCap {
            type_: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            ..Default::default()
        };
        if xioctl(|| unsafe { ioctl::cropcap(fd, &mut cropcap) }).is_ok() {
            let aspect = cropcap.pixelaspect;
            anyhow::ensure!(
                aspect.numerator == 0
                    || aspect.denominator == 0
                    || aspect.numerator == aspect.denominator,
                "{node} has non-square pixels ({}/{})",
                aspect.numerator,
                aspect.denominator
            );
        }

        let bytesperline = usize::try_from(pix.bytesperline.max(pix.width))?;
        let fps = Self::configure_frame_interval(fd, pixel_format, pix.width, pix.height);

        let mut req = V4l2RequestBuffers {
            count: V4L2_MMAP_BUFFER_COUNT,
            type_: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            memory: V4L2_MEMORY_MMAP,
            capabilities: 0,
            flags: 0,
            reserved: [0; 3],
        };
        xioctl(|| unsafe { ioctl::reqbufs(fd, &mut req) }).map_err(|err| {
            if err.raw_os_error() == Some(libc::EBUSY) {
                anyhow::anyhow!("Device '{node}' is busy (EBUSY)")
            } else {
                anyhow::anyhow!("VIDIOC_REQBUFS failed on {node}: {err}")
            }
        })?;
        anyhow::ensure!(
            req.count >= 2,
            "{node} allocated only {} mmap buffer(s)",
            req.count
        );

        let mut buffers = Vec::with_capacity(req.count as usize);
        for index in 0..req.count {
            let mut buf = V4l2Buffer {
                index,
                type_: V4L2_BUF_TYPE_VIDEO_CAPTURE,
                memory: V4L2_MEMORY_MMAP,
                ..Default::default()
            };
            xioctl(|| unsafe { ioctl::querybuf(fd, &mut buf) })?;
            let len = usize::try_from(buf.length)?;
            let offset = unsafe { libc::off_t::from(buf.m.offset) };
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    offset,
                )
            };
            if ptr == libc::MAP_FAILED {
                let err = std::io::Error::last_os_error();
                anyhow::bail!("mmap failed for {node} buffer {index}: {err}");
            }
            buffers.push(MmapBuffer { ptr, len });
            xioctl(|| unsafe { ioctl::qbuf(fd, &mut buf) })?;
        }

        let mut camera = Self {
            buffers,
            file,
            node: node.to_string(),
            width: pix.width,
            height: pix.height,
            pixel_format,
            bytesperline,
            levels: Box::new(grey_levels(&pix)),
            fps,
            streaming: false,
            dropped_frame_logged: false,
        };

        let stream_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        xioctl(|| unsafe { ioctl::streamon(fd, &stream_type) }).map_err(|err| {
            if err.raw_os_error() == Some(libc::EBUSY) {
                anyhow::anyhow!("Device '{node}' is busy (EBUSY)")
            } else {
                anyhow::anyhow!("VIDIOC_STREAMON failed on {node}: {err}")
            }
        })?;
        camera.streaming = true;

        Ok(camera)
    }

    fn configure_frame_interval(fd: i32, pixel_format: u32, width: u32, height: u32) -> f64 {
        let mut parm = V4l2StreamParm::default();
        if xioctl(|| unsafe { ioctl::g_parm(fd, &mut parm) }).is_err() {
            return gaze_core::config::DEFAULT_CAMERA_FPS;
        }
        let mut interval = unsafe { (*parm.parm.capture).timeperframe };
        if let Some(shortest) = shortest_frame_interval(fd, pixel_format, width, height)
            && (interval.numerator == 0
                || interval.denominator == 0
                || is_shorter_interval(shortest, interval))
        {
            let mut requested = V4l2StreamParm::default();
            requested.parm.capture = ManuallyDrop::new(V4l2CaptureParm {
                timeperframe: shortest,
                ..Default::default()
            });
            if xioctl(|| unsafe { ioctl::s_parm(fd, &mut requested) }).is_ok() {
                interval = unsafe { (*requested.parm.capture).timeperframe };
            }
        }
        if interval.numerator > 0 && interval.denominator > 0 {
            f64::from(interval.denominator) / f64::from(interval.numerator)
        } else {
            gaze_core::config::DEFAULT_CAMERA_FPS
        }
    }

    pub(super) fn width(&self) -> u32 {
        self.width
    }

    pub(super) fn height(&self) -> u32 {
        self.height
    }

    pub(super) fn fps(&self) -> f64 {
        self.fps
    }

    pub(super) fn pixel_format(&self) -> String {
        format_fourcc(self.pixel_format)
    }

    /// Drains any frames queued before verification starts so pre-warmed streams cannot
    /// replay an older buffered capture.
    pub(super) fn drain_stale_frames(&mut self) -> usize {
        let fd = self.file.as_raw_fd();
        let mut drained = 0;
        for _ in 0..self.buffers.len().max(1) * 4 {
            let mut buf = V4l2Buffer {
                type_: V4L2_BUF_TYPE_VIDEO_CAPTURE,
                memory: V4L2_MEMORY_MMAP,
                ..Default::default()
            };
            match xioctl(|| unsafe { ioctl::dqbuf(fd, &mut buf) }) {
                Ok(()) => {
                    drained += 1;
                    if xioctl(|| unsafe { ioctl::qbuf(fd, &mut buf) }).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        drained
    }

    fn poll_dequeued<T>(
        &mut self,
        timeout_ms: i32,
        stream_error: &mut Option<String>,
        convert: impl FnOnce(&[u8], usize, usize, usize, &[u8; 256]) -> anyhow::Result<T>,
    ) -> Result<Option<T>, ()> {
        let fd = self.file.as_raw_fd();
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };

        let ready = loop {
            let ret = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if ret >= 0 {
                break ret;
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                *stream_error = Some(format!("V4L2 poll failed on {}: {err}", self.node));
                return Err(());
            }
        };

        if ready == 0 {
            return Ok(None);
        }
        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            *stream_error = Some(format!(
                "V4L2 device {} reported stream error/disconnect",
                self.node
            ));
            return Err(());
        }

        let mut newest: Option<V4l2Buffer> = None;
        loop {
            let mut buf = V4l2Buffer {
                type_: V4L2_BUF_TYPE_VIDEO_CAPTURE,
                memory: V4L2_MEMORY_MMAP,
                ..Default::default()
            };
            match xioctl(|| unsafe { ioctl::dqbuf(fd, &mut buf) }) {
                Ok(()) => {
                    if let Some(mut stale) = newest.replace(buf)
                        && let Err(err) = xioctl(|| unsafe { ioctl::qbuf(fd, &mut stale) })
                    {
                        *stream_error = Some(format!("VIDIOC_QBUF failed on {}: {err}", self.node));
                        return Err(());
                    }
                }
                Err(err) if err.raw_os_error() == Some(libc::EAGAIN) => break,
                Err(err) => {
                    *stream_error = Some(format!("VIDIOC_DQBUF failed on {}: {err}", self.node));
                    return Err(());
                }
            }
        }
        let Some(mut buf) = newest else {
            return Ok(None);
        };

        let frame_result = if buf.flags & V4L2_BUF_FLAG_ERROR != 0 {
            Err(anyhow::anyhow!("V4L2 driver flagged frame error"))
        } else if let Some(mapped) = self.buffers.get(buf.index as usize) {
            let raw = mapped.as_slice();
            let valid_len = if buf.bytesused > 0 {
                (buf.bytesused as usize).min(raw.len())
            } else {
                raw.len()
            };
            convert(
                &raw[..valid_len],
                self.width as usize,
                self.height as usize,
                self.bytesperline,
                &self.levels,
            )
        } else {
            Err(anyhow::anyhow!(
                "V4L2 returned out-of-range buffer index {}",
                buf.index
            ))
        };

        if let Err(err) = xioctl(|| unsafe { ioctl::qbuf(fd, &mut buf) }) {
            *stream_error = Some(format!("VIDIOC_QBUF failed on {}: {err}", self.node));
            return Err(());
        }

        match frame_result {
            Ok(value) => Ok(Some(value)),
            Err(err) => {
                if self.dropped_frame_logged {
                    debug!("Dropping V4L2 IR frame: {err:#}");
                } else {
                    warn!("Dropping V4L2 IR frame: {err:#}");
                    self.dropped_frame_logged = true;
                }
                Ok(None)
            }
        }
    }

    pub(super) fn poll_frame(
        &mut self,
        timeout_ms: i32,
        stream_error: &mut Option<String>,
    ) -> FramePoll {
        match self.poll_dequeued(timeout_ms, stream_error, grey_capture_frame) {
            Ok(Some(mat)) => FramePoll::Frame(mat),
            Ok(None) => FramePoll::Timeout,
            Err(()) => FramePoll::Ended,
        }
    }

    pub(super) fn poll_ir_sample(
        &mut self,
        timeout_ms: i32,
        min_lit_luma: u8,
        stream_error: &mut Option<String>,
    ) -> IrSamplePoll {
        enum RawSample {
            Lit(Mat, u8),
            Dark(u8),
        }
        match self.poll_dequeued(
            timeout_ms,
            stream_error,
            |raw, width, height, bytesperline, levels| {
                let luma = grey_mean_luma(raw, width, height, bytesperline, levels)?;
                if luma < min_lit_luma {
                    return Ok(RawSample::Dark(luma));
                }
                let mat = grey_capture_frame(raw, width, height, bytesperline, levels)?;
                Ok(RawSample::Lit(mat, luma))
            },
        ) {
            Ok(Some(RawSample::Lit(mat, luma))) => IrSamplePoll::Lit(mat, luma),
            Ok(Some(RawSample::Dark(luma))) => IrSamplePoll::Dark(luma),
            Ok(None) => IrSamplePoll::Timeout,
            Err(()) => IrSamplePoll::Ended,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{frame_mean_luma, frame_to_bytes};

    #[test]
    fn greyscale_detection_ignores_color_and_packed_yuv_formats() {
        assert!(offers_greyscale(&["GREY", "MJPG"]));
        assert!(offers_greyscale(&["Y10", "Y8I"]));
        assert!(!offers_greyscale(&["MJPG", "YUYV"]));
        assert!(!offers_greyscale(&["Y41P", "Y444", "YU12", "NV12"]));
        assert!(!offers_greyscale(&[] as &[&str]));
    }

    #[test]
    fn greyscale_sibling_must_share_the_usb_device() {
        fn sibling(node: &str, device: &str, grey: bool) -> Option<String> {
            let nodes = ["/dev/video0", "/dev/video2", "/dev/video4"].map(String::from);
            let device_of = |node: &str| match node {
                "/dev/video4" => Some("dock".to_string()),
                _ => Some("laptop".to_string()),
            };
            let formats_of = |node: &str| match node {
                "/dev/video0" => Some(vec!["MJPG".to_string(), "YUYV".to_string()]),
                _ if grey => Some(vec!["GREY".to_string()]),
                _ => Some(vec!["NV12".to_string()]),
            };
            greyscale_sibling(node, device, &nodes, device_of, formats_of)
        }

        assert_eq!(
            sibling("/dev/video0", "laptop", true).as_deref(),
            Some("/dev/video2")
        );
        assert_eq!(sibling("/dev/video0", "laptop", false), None);
        assert_eq!(sibling("/dev/video9", "elsewhere", true), None);
    }

    fn full_range() -> [u8; 256] {
        std::array::from_fn(|v| v as u8)
    }

    #[test]
    fn v4l2_uapi_layouts_match_the_kernel() {
        if !DIRECT_CAPTURE_SUPPORTED {
            return;
        }
        assert_eq!(size_of::<V4l2FmtDesc>(), 64);
        assert_eq!(std::mem::offset_of!(V4l2FmtDesc, pixelformat), 44);
        assert_eq!(size_of::<V4l2Format>(), 208);
        assert_eq!(std::mem::offset_of!(V4l2Format, fmt), 8);
        assert_eq!(size_of::<V4l2PixFormat>(), 48);
        assert_eq!(size_of::<V4l2StreamParm>(), 204);
        assert_eq!(size_of::<V4l2RequestBuffers>(), 20);
        assert_eq!(size_of::<V4l2Buffer>(), 88);
        assert_eq!(std::mem::offset_of!(V4l2Buffer, memory), 60);
        assert_eq!(std::mem::offset_of!(V4l2Buffer, m), 64);
        assert_eq!(std::mem::offset_of!(V4l2Buffer, length), 72);
        assert_eq!(size_of::<V4l2CropCap>(), 44);
        assert_eq!(std::mem::offset_of!(V4l2CropCap, pixelaspect), 36);
        assert_eq!(size_of::<V4l2FrmSizeEnum>(), 44);
        assert_eq!(size_of::<V4l2FrmIvalEnum>(), 52);
        assert_eq!(std::mem::offset_of!(V4l2FrmIvalEnum, interval), 20);
    }

    #[test]
    fn frame_sizes_read_discrete_and_stepwise_maximums() {
        let discrete = V4l2FrmSizeEnum {
            type_: V4L2_FRMSIZE_TYPE_DISCRETE,
            size: [640, 360, 0, 0, 0, 0],
            ..Default::default()
        };
        assert_eq!(frame_size_of(&discrete), (640, 360));
        let stepwise = V4l2FrmSizeEnum {
            type_: 3,
            size: [160, 1280, 16, 120, 720, 8],
            ..Default::default()
        };
        assert_eq!(frame_size_of(&stepwise), (1280, 720));
    }

    #[test]
    fn shorter_intervals_mean_higher_frame_rates() {
        let fps30 = V4l2Fract {
            numerator: 1,
            denominator: 30,
        };
        let fps15 = V4l2Fract {
            numerator: 2,
            denominator: 30,
        };
        assert!(is_shorter_interval(fps30, fps15));
        assert!(!is_shorter_interval(fps15, fps30));
        assert!(!is_shorter_interval(fps30, fps30));
    }

    #[test]
    fn capture_frames_scale_to_the_pipeline_height_and_keep_aspect() {
        let raw = [0u8, 0, 200, 200, 0, 0, 200, 200];
        let mat = grey_capture_frame(&raw, 4, 2, 4, &full_range()).unwrap();
        assert_eq!((mat.cols(), mat.rows()), (960, CAPTURE_FRAME_HEIGHT));
        let bytes = frame_to_bytes(&mat).unwrap();
        assert_eq!(&bytes[..3], [200, 200, 200]);
        assert_eq!(&bytes[bytes.len() - 3..], [0, 0, 0]);

        let wide = vec![77u8; 640 * 360];
        let mat = grey_capture_frame(&wide, 640, 360, 640, &full_range()).unwrap();
        assert_eq!((mat.cols(), mat.rows()), (853, CAPTURE_FRAME_HEIGHT));
        assert!(frame_to_bytes(&mat).unwrap().iter().all(|&v| v == 77));
    }

    #[test]
    fn capture_frames_already_at_the_pipeline_height_are_not_rescaled() {
        let raw = vec![9u8; 2 * 480];
        let mat = grey_capture_frame(&raw, 2, 480, 2, &full_range()).unwrap();
        assert_eq!((mat.cols(), mat.rows()), (2, CAPTURE_FRAME_HEIGHT));
    }

    #[test]
    fn grey_conversion_mirrors_horizontally_and_expands_channels() {
        // 3x2 GREY image with stride 4 (1 byte padding per row):
        // row 0: [10, 20, 30 | pad=99] -> mirrored BGR: [30,30,30, 20,20,20, 10,10,10]
        // row 1: [40, 50, 60 | pad=88] -> mirrored BGR: [60,60,60, 50,50,50, 40,40,40]
        let raw = [10u8, 20, 30, 99, 40, 50, 60, 88];
        let mat = grey_to_mirrored_bgr_mat(&raw, 3, 2, 4, &full_range()).unwrap();
        assert_eq!((mat.cols(), mat.rows()), (3, 2));
        assert_eq!(
            frame_to_bytes(&mat).unwrap(),
            [
                30, 30, 30, 20, 20, 20, 10, 10, 10, 60, 60, 60, 50, 50, 50, 40, 40, 40
            ]
        );
    }

    #[test]
    fn grey_conversion_rejects_invalid_dimensions_or_truncated_buffers() {
        assert!(grey_to_mirrored_bgr_mat(&[1, 2, 3], 0, 1, 1, &full_range()).is_err());
        assert!(grey_to_mirrored_bgr_mat(&[1, 2, 3], 4, 1, 3, &full_range()).is_err());
        assert!(grey_to_mirrored_bgr_mat(&[1, 2, 3], 2, 2, 2, &full_range()).is_err());
    }

    #[test]
    fn grey_mean_luma_handles_padding_and_matches_bt601_grey() {
        // Row 0: [0, 50, 100 | pad=255]
        // Row 1: [150, 200, 250 | pad=255]
        // Exact mean of [0, 50, 100, 150, 200, 250] = 750 / 6 = 125.
        let raw = [0u8, 50, 100, 255, 150, 200, 250, 255];
        let luma = grey_mean_luma(&raw, 3, 2, 4, &full_range()).unwrap();
        let mat = grey_to_mirrored_bgr_mat(&raw, 3, 2, 4, &full_range()).unwrap();
        assert_eq!(luma, 125);
        assert_eq!(luma, frame_mean_luma(&mat).unwrap());

        let limited = grey_levels(&V4l2PixFormat::default());
        let luma = grey_mean_luma(&raw, 3, 2, 4, &limited).unwrap();
        let mat = grey_to_mirrored_bgr_mat(&raw, 3, 2, 4, &limited).unwrap();
        assert_eq!(luma, frame_mean_luma(&mat).unwrap());
    }

    #[test]
    fn limited_range_grey_expands_like_gstreamer() {
        let limited = grey_levels(&V4l2PixFormat::default());
        assert_eq!(
            (limited[0], limited[16], limited[235], limited[255]),
            (0, 0, 255, 255)
        );
        for (raw, gstreamer) in [(19u8, 1u8), (30, 14), (64, 54), (128, 128), (200, 212)] {
            let expanded = limited[usize::from(raw)];
            assert!(
                expanded.abs_diff(gstreamer) <= 3,
                "{raw} expanded to {expanded}, GStreamer gives {gstreamer}"
            );
        }

        for pix in [
            V4l2PixFormat {
                quantization: V4L2_QUANTIZATION_FULL_RANGE,
                ..Default::default()
            },
            V4l2PixFormat {
                colorspace: V4L2_COLORSPACE_JPEG,
                ..Default::default()
            },
        ] {
            assert_eq!(grey_levels(&pix), full_range());
        }
    }

    #[test]
    fn ir_capture_prefers_grey_and_falls_back_to_nv12() {
        let yuyv = u32::from_le_bytes(*b"YUYV");
        let mjpg = u32::from_le_bytes(*b"MJPG");
        assert_eq!(
            preferred_ir_pixel_format(&[V4L2_PIX_FMT_NV12, V4L2_PIX_FMT_GREY]),
            V4L2_PIX_FMT_GREY
        );
        assert_eq!(
            preferred_ir_pixel_format(&[yuyv, V4L2_PIX_FMT_NV12]),
            V4L2_PIX_FMT_NV12
        );
        assert_eq!(preferred_ir_pixel_format(&[yuyv, mjpg]), V4L2_PIX_FMT_GREY);
        assert_eq!(preferred_ir_pixel_format(&[]), V4L2_PIX_FMT_GREY);
    }

    #[test]
    fn nv12_frames_read_only_the_luma_plane() {
        let luma = [10u8, 20, 30, 99, 40, 50, 60, 88];
        let mut nv12 = luma.to_vec();
        nv12.extend_from_slice(&[200, 7, 200, 7]);
        assert_eq!(
            frame_to_bytes(&grey_to_mirrored_bgr_mat(&nv12, 3, 2, 4, &full_range()).unwrap())
                .unwrap(),
            frame_to_bytes(&grey_to_mirrored_bgr_mat(&luma, 3, 2, 4, &full_range()).unwrap())
                .unwrap()
        );
        assert_eq!(
            grey_mean_luma(&nv12, 3, 2, 4, &full_range()).unwrap(),
            grey_mean_luma(&luma, 3, 2, 4, &full_range()).unwrap()
        );
    }

    #[test]
    fn grey_mean_luma_rejects_invalid_buffers() {
        assert!(grey_mean_luma(&[1, 2, 3], 0, 1, 1, &full_range()).is_err());
        assert!(grey_mean_luma(&[1, 2, 3], 4, 1, 3, &full_range()).is_err());
        assert!(grey_mean_luma(&[1, 2, 3], 2, 2, 2, &full_range()).is_err());
    }
}
