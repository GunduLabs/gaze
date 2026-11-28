// SPDX-FileCopyrightText: 2026 Hamza Gouda
// SPDX-License-Identifier: GPL-3.0-or-later

//! Direct Linux V4L2 `mmap` capture backend for monochrome `GREY` IR cameras.
//!
//! Bypasses GStreamer pipeline construction, `decodebin`/`videoconvert`/`videoscale`,
//! and async teardown for privileged IR verification on UVC `GREY` nodes, falling
//! back cleanly to GStreamer whenever a camera requires another pixel format or
//! media-controller routing.

use std::fs::OpenOptions;
use std::mem::{ManuallyDrop, size_of};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

use opencv::core::Mat;
use opencv::prelude::*;
use tracing::warn;

use super::FramePoll;
use super::source::{V4L2_CAP_IO_MC, V4l2Capability, VIDIOC_QUERYCAP, effective_device_caps};

const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_MEMORY_MMAP: u32 = 1;
const V4L2_BUF_FLAG_ERROR: u32 = 0x0040;
const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
const V4L2_CAP_STREAMING: u32 = 0x0400_0000;
const V4L2_PIX_FMT_GREY: u32 = u32::from_le_bytes(*b"GREY");
const V4L2_MMAP_BUFFER_COUNT: u32 = 4;

const fn ioc(dir: u32, kind: u8, nr: u8, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | ((kind as u32) << 8) | (nr as u32)
}

const fn iow<T>(kind: u8, nr: u8) -> u32 {
    ioc(1, kind, nr, size_of::<T>())
}

const fn iowr<T>(kind: u8, nr: u8) -> u32 {
    ioc(3, kind, nr, size_of::<T>())
}

const VIDIOC_G_FMT: u32 = iowr::<V4l2Format>(b'V', 4);
const VIDIOC_S_FMT: u32 = iowr::<V4l2Format>(b'V', 5);
const VIDIOC_REQBUFS: u32 = iowr::<V4l2RequestBuffers>(b'V', 8);
const VIDIOC_QUERYBUF: u32 = iowr::<V4l2Buffer>(b'V', 9);
const VIDIOC_QBUF: u32 = iowr::<V4l2Buffer>(b'V', 15);
const VIDIOC_DQBUF: u32 = iowr::<V4l2Buffer>(b'V', 17);
const VIDIOC_STREAMON: u32 = iow::<u32>(b'V', 18);
const VIDIOC_STREAMOFF: u32 = iow::<u32>(b'V', 19);
const VIDIOC_G_PARM: u32 = iowr::<V4l2StreamParm>(b'V', 21);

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

fn xioctl<T>(fd: i32, request: u32, arg: *mut T) -> std::io::Result<()> {
    loop {
        let ret = unsafe { libc::ioctl(fd, request as libc::Ioctl, arg) };
        if ret != -1 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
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

/// Computes mean pixel luma directly from a planar 8-bit `GREY` buffer without allocating a
/// 3-channel OpenCV `Mat`. Because [`grey_to_mirrored_bgr_mat`] broadcasts `B = G = R = v`,
/// BT.601 luma `(29*v + 150*v + 77*v) >> 8 == v` equals the average raw `GREY` byte value.
fn grey_mean_luma(
    src: &[u8],
    width: usize,
    height: usize,
    bytesperline: usize,
) -> anyhow::Result<u8> {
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

    let mut sum: u64 = 0;
    for y in 0..height {
        let row_start = y * bytesperline;
        let src_row = &src[row_start..row_start + width];
        sum += src_row.iter().map(|&v| u64::from(v)).sum::<u64>();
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
) -> anyhow::Result<Mat> {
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
            dst_pixel[0] = v;
            dst_pixel[1] = v;
            dst_pixel[2] = v;
        }
    }

    Ok(mat)
}

pub(super) struct V4l2IrCamera {
    // Field order matters as a safety backstop: unmap buffers before closing `file`.
    buffers: Vec<MmapBuffer>,
    file: std::fs::File,
    node: String,
    width: u32,
    height: u32,
    bytesperline: usize,
    fps: f64,
    streaming: bool,
}

impl Drop for V4l2IrCamera {
    fn drop(&mut self) {
        if self.streaming {
            let mut buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            let _ = xioctl(self.file.as_raw_fd(), VIDIOC_STREAMOFF, &mut buf_type);
            self.streaming = false;
        }
        self.buffers.clear();
    }
}

impl V4l2IrCamera {
    fn query_device_caps(fd: i32) -> std::io::Result<u32> {
        let mut cap = V4l2Capability {
            _driver: [0; 16],
            _card: [0; 32],
            _bus_info: [0; 32],
            _version: 0,
            capabilities: 0,
            device_caps: 0,
            _reserved: [0; 3],
        };
        xioctl(fd, VIDIOC_QUERYCAP as u32, &mut cap)?;
        Ok(effective_device_caps(cap.capabilities, cap.device_caps))
    }

    pub(super) fn open(node: &str, requested_size: Option<(u32, u32)>) -> anyhow::Result<Self> {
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
        xioctl(fd, VIDIOC_G_FMT, &mut fmt)?;
        let current_pix = unsafe { *fmt.fmt.pix };
        if current_pix.pixelformat != V4L2_PIX_FMT_GREY || requested_size.is_some() {
            let mut desired = current_pix;
            desired.pixelformat = V4L2_PIX_FMT_GREY;
            if let Some((w, h)) = requested_size {
                desired.width = w;
                desired.height = h;
            }
            fmt.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            fmt.fmt.pix = ManuallyDrop::new(desired);
            xioctl(fd, VIDIOC_S_FMT, &mut fmt)?;
        }

        let pix = unsafe { *fmt.fmt.pix };
        anyhow::ensure!(
            pix.pixelformat == V4L2_PIX_FMT_GREY,
            "{node} uses pixel format {}, not GREY",
            format_fourcc(pix.pixelformat)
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

        let bytesperline = usize::try_from(pix.bytesperline.max(pix.width))?;
        let mut parm = V4l2StreamParm::default();
        let fps = if xioctl(fd, VIDIOC_G_PARM, &mut parm).is_ok() {
            let tpf = unsafe { (*parm.parm.capture).timeperframe };
            if tpf.numerator > 0 && tpf.denominator > 0 {
                f64::from(tpf.denominator) / f64::from(tpf.numerator)
            } else {
                gaze_core::config::DEFAULT_CAMERA_FPS
            }
        } else {
            gaze_core::config::DEFAULT_CAMERA_FPS
        };

        let mut req = V4l2RequestBuffers {
            count: V4L2_MMAP_BUFFER_COUNT,
            type_: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            memory: V4L2_MEMORY_MMAP,
            capabilities: 0,
            flags: 0,
            reserved: [0; 3],
        };
        xioctl(fd, VIDIOC_REQBUFS, &mut req).map_err(|err| {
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
            xioctl(fd, VIDIOC_QUERYBUF, &mut buf)?;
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
            xioctl(fd, VIDIOC_QBUF, &mut buf)?;
        }

        let mut camera = Self {
            buffers,
            file,
            node: node.to_string(),
            width: pix.width,
            height: pix.height,
            bytesperline,
            fps,
            streaming: false,
        };

        let mut stream_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        xioctl(fd, VIDIOC_STREAMON, &mut stream_type).map_err(|err| {
            if err.raw_os_error() == Some(libc::EBUSY) {
                anyhow::anyhow!("Device '{node}' is busy (EBUSY)")
            } else {
                anyhow::anyhow!("VIDIOC_STREAMON failed on {node}: {err}")
            }
        })?;
        camera.streaming = true;

        Ok(camera)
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

    fn poll_dequeued<T>(
        &mut self,
        timeout_ms: i32,
        stream_error: &mut Option<String>,
        convert: impl FnOnce(&[u8], usize, usize, usize) -> anyhow::Result<T>,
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

        let mut buf = V4l2Buffer {
            type_: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            memory: V4L2_MEMORY_MMAP,
            ..Default::default()
        };
        if let Err(err) = xioctl(fd, VIDIOC_DQBUF, &mut buf) {
            if err.raw_os_error() == Some(libc::EAGAIN) {
                return Ok(None);
            }
            *stream_error = Some(format!("VIDIOC_DQBUF failed on {}: {err}", self.node));
            return Err(());
        }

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
            )
        } else {
            Err(anyhow::anyhow!(
                "V4L2 returned out-of-range buffer index {}",
                buf.index
            ))
        };

        if let Err(err) = xioctl(fd, VIDIOC_QBUF, &mut buf) {
            *stream_error = Some(format!("VIDIOC_QBUF failed on {}: {err}", self.node));
            return Err(());
        }

        match frame_result {
            Ok(value) => Ok(Some(value)),
            Err(err) => {
                warn!("Dropping V4L2 IR frame: {err:#}");
                Ok(None)
            }
        }
    }

    pub(super) fn poll_frame(
        &mut self,
        timeout_ms: i32,
        stream_error: &mut Option<String>,
    ) -> FramePoll {
        match self.poll_dequeued(timeout_ms, stream_error, grey_to_mirrored_bgr_mat) {
            Ok(Some(mat)) => FramePoll::Frame(mat),
            Ok(None) => FramePoll::Timeout,
            Err(()) => FramePoll::Ended,
        }
    }

    pub(super) fn poll_ir_sample(
        &mut self,
        timeout_ms: i32,
        dark_luma_threshold: u8,
        stream_error: &mut Option<String>,
    ) -> IrSamplePoll {
        enum RawSample {
            Lit(Mat, u8),
            Dark(u8),
        }
        match self.poll_dequeued(
            timeout_ms,
            stream_error,
            |raw, width, height, bytesperline| {
                let luma = grey_mean_luma(raw, width, height, bytesperline)?;
                if luma < dark_luma_threshold {
                    return Ok(RawSample::Dark(luma));
                }
                let mat = grey_to_mirrored_bgr_mat(raw, width, height, bytesperline)?;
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
    use crate::camera::frame_to_bytes;

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn v4l2_uapi_layouts_and_ioctls_match_linux_x86_64() {
        assert_eq!(VIDIOC_G_FMT, 0xc0d0_5604);
        assert_eq!(VIDIOC_S_FMT, 0xc0d0_5605);
        assert_eq!(VIDIOC_REQBUFS, 0xc014_5608);
        assert_eq!(VIDIOC_QUERYBUF, 0xc058_5609);
        assert_eq!(VIDIOC_QBUF, 0xc058_560f);
        assert_eq!(VIDIOC_DQBUF, 0xc058_5611);
        assert_eq!(VIDIOC_STREAMON, 0x4004_5612);
        assert_eq!(VIDIOC_STREAMOFF, 0x4004_5613);
        assert_eq!(VIDIOC_G_PARM, 0xc0cc_5615);

        assert_eq!(size_of::<V4l2Format>(), 208);
        assert_eq!(std::mem::offset_of!(V4l2Format, fmt), 8);
        assert_eq!(size_of::<V4l2PixFormat>(), 48);
        assert_eq!(size_of::<V4l2StreamParm>(), 204);
        assert_eq!(size_of::<V4l2RequestBuffers>(), 20);
        assert_eq!(size_of::<V4l2Buffer>(), 88);
        assert_eq!(std::mem::offset_of!(V4l2Buffer, memory), 60);
        assert_eq!(std::mem::offset_of!(V4l2Buffer, m), 64);
        assert_eq!(std::mem::offset_of!(V4l2Buffer, length), 72);
    }

    #[test]
    fn grey_conversion_mirrors_horizontally_and_expands_channels() {
        // 3x2 GREY image with stride 4 (1 byte padding per row):
        // row 0: [10, 20, 30 | pad=99] -> mirrored BGR: [30,30,30, 20,20,20, 10,10,10]
        // row 1: [40, 50, 60 | pad=88] -> mirrored BGR: [60,60,60, 50,50,50, 40,40,40]
        let raw = [10u8, 20, 30, 99, 40, 50, 60, 88];
        let mat = grey_to_mirrored_bgr_mat(&raw, 3, 2, 4).unwrap();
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
        assert!(grey_to_mirrored_bgr_mat(&[1, 2, 3], 0, 1, 1).is_err());
        assert!(grey_to_mirrored_bgr_mat(&[1, 2, 3], 4, 1, 3).is_err());
        assert!(grey_to_mirrored_bgr_mat(&[1, 2, 3], 2, 2, 2).is_err());
    }

    #[test]
    fn grey_mean_luma_handles_padding_and_matches_bt601_grey() {
        // Row 0: [0, 50, 100 | pad=255]
        // Row 1: [150, 200, 250 | pad=255]
        // Exact mean of [0, 50, 100, 150, 200, 250] = 750 / 6 = 125.
        let raw = [0u8, 50, 100, 255, 150, 200, 250, 255];
        let luma = grey_mean_luma(&raw, 3, 2, 4).unwrap();
        let mat = grey_to_mirrored_bgr_mat(&raw, 3, 2, 4).unwrap();
        assert_eq!(luma, 125);
        assert_eq!(luma, crate::face::frame_mean_luma(&mat).unwrap());
    }

    #[test]
    fn grey_mean_luma_rejects_invalid_buffers() {
        assert!(grey_mean_luma(&[1, 2, 3], 0, 1, 1).is_err());
        assert!(grey_mean_luma(&[1, 2, 3], 4, 1, 3).is_err());
        assert!(grey_mean_luma(&[1, 2, 3], 2, 2, 2).is_err());
    }
}
