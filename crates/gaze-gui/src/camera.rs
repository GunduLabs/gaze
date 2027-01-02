// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::i18n::{tr, trf};
use gaze_core::dbus::CaptureStatus;
use gaze_vision::camera::{Camera, frame_to_bytes};
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use opencv::prelude::MatTraitConst;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, TrySendError};
use std::thread;
use tracing::error;

struct FrameData {
    rgb_bytes: Vec<u8>,
    width: i32,
    height: i32,
}

fn aspect_ratio(width: i32, height: i32) -> Option<f64> {
    if height > 0 {
        Some(width as f64 / height as f64)
    } else {
        None
    }
}

fn update_aspect(
    frame_aspect: &Cell<f64>,
    aspect_frame: &gtk4::AspectFrame,
    width: i32,
    height: i32,
) {
    if let Some(aspect) = aspect_ratio(width, height) {
        frame_aspect.set(aspect);
        aspect_frame.set_ratio(aspect as f32);
    }
}

/// GTK's R8g8b8 texture format expects RGB, so swap each BGR pixel in place.
fn bgr_to_rgb(bytes: &mut [u8]) {
    for chunk in bytes.as_chunks_mut::<3>().0 {
        chunk.swap(0, 2);
    }
}

/// Letterboxed view size for the overlay ellipse, matching the draw closure.
fn overlay_view_size(width: f64, height: f64, aspect: f64) -> (f64, f64) {
    if aspect > 0.0 {
        if width / height > aspect {
            (height * aspect, height)
        } else {
            (width, width / aspect)
        }
    } else {
        (width, height)
    }
}

fn status_style(status: CaptureStatus, active: bool) -> (f64, f64, f64, f64) {
    if !active {
        return (0.6, 0.6, 0.6, 0.4);
    }
    match status {
        CaptureStatus::NoFace | CaptureStatus::Unused => (0.6, 0.6, 0.6, 0.5),
        CaptureStatus::TooDark
        | CaptureStatus::NotCentered
        | CaptureStatus::Clipped
        | CaptureStatus::TooFar
        | CaptureStatus::TooClose => (1.0, 0.8, 0.2, 0.7),
        CaptureStatus::Ready | CaptureStatus::Usable => (0.2, 0.9, 0.4, 0.85),
    }
}

fn status_label(status: CaptureStatus) -> &'static str {
    match status {
        CaptureStatus::Unused => tr("Camera Not Activated"), // This should never be shown
        CaptureStatus::NoFace => tr("No Face"),
        CaptureStatus::TooDark => tr("Need More Light"),
        CaptureStatus::NotCentered => tr("Not Centered"),
        CaptureStatus::Clipped => tr("Face Clipped"),
        CaptureStatus::TooFar => tr("Come Closer"),
        CaptureStatus::TooClose => tr("Back Up"),
        CaptureStatus::Ready | CaptureStatus::Usable => tr("Ready"),
    }
}

async fn join_in_background(handle: Option<thread::JoinHandle<()>>) {
    if let Some(handle) = handle {
        let _ = gtk4::gio::spawn_blocking(move || handle.join()).await;
    }
}

pub struct CameraFeed {
    pub picture: gtk4::Picture,
    guide: gtk4::DrawingArea,
    rx: Rc<RefCell<Option<mpsc::Receiver<FrameData>>>>,
    thread_handle: RefCell<Option<thread::JoinHandle<()>>>,
    stop_flag: Arc<AtomicBool>,
    face_status: Rc<RefCell<CaptureStatus>>,
    is_active: Rc<RefCell<bool>>,
    frame_aspect: Rc<Cell<f64>>,
    aspect_frame: gtk4::AspectFrame,
    timer: Rc<RefCell<Option<glib::SourceId>>>,
    error_label: gtk4::Label,
    open_error: RefCell<Option<mpsc::Receiver<String>>>,
}

impl CameraFeed {
    pub fn new(device: &gaze_core::config::CameraSources) -> Self {
        let (tx, rx) = mpsc::sync_channel::<FrameData>(1);
        let (error_tx, error_rx) = mpsc::channel::<String>();
        let device = device.clone();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = stop_flag.clone();

        let thread_handle = thread::spawn(move || {
            let mut cam = match Camera::open_rgb(&device) {
                Ok(c) => c,
                Err(err) => {
                    error!(%err, "Camera open failed");
                    let _ = error_tx.send(err.to_string());
                    return;
                }
            };

            // Enrollment waits for this thread to release the camera, so poll interruptibly;
            // plain iteration would hold it until a frame arrives, forever on a dead camera.
            while let Some(frame) = cam.next_interruptible(&stop_clone) {
                let Ok(bytes) = frame_to_bytes(&frame) else {
                    continue;
                };

                let mut rgb = bytes;
                bgr_to_rgb(&mut rgb);

                let Ok(size) = frame.size() else {
                    continue;
                };

                let frame_data = FrameData {
                    rgb_bytes: rgb,
                    width: size.width,
                    height: size.height,
                };
                if matches!(tx.try_send(frame_data), Err(TrySendError::Disconnected(_))) {
                    break;
                }
            }
        });

        Self::assemble(Some(rx), Some(error_rx), Some(thread_handle), stop_flag)
    }
    pub fn new_guidance_only() -> Self {
        Self::assemble(None, None, None, Arc::new(AtomicBool::new(false)))
    }

    fn assemble(
        rx: Option<mpsc::Receiver<FrameData>>,
        open_error: Option<mpsc::Receiver<String>>,
        thread_handle: Option<thread::JoinHandle<()>>,
        stop_flag: Arc<AtomicBool>,
    ) -> Self {
        let picture = gtk4::Picture::new();
        picture.set_content_fit(gtk4::ContentFit::Contain);

        let overlay = gtk4::Overlay::new();
        overlay.set_child(Some(&picture));

        let face_status = Rc::new(RefCell::new(CaptureStatus::NoFace));
        let is_active = Rc::new(RefCell::new(false));
        let frame_aspect = Rc::new(Cell::new(0.0f64));
        let draw_status = face_status.clone();
        let draw_active = is_active.clone();
        let draw_aspect = frame_aspect.clone();
        let guide = gtk4::DrawingArea::new();
        guide.set_draw_func(move |area, cr, width, height| {
            let status = *draw_status.borrow();
            let active = *draw_active.borrow();

            let w = width as f64;
            let h = height as f64;
            let (view_w, view_h) = overlay_view_size(w, h, draw_aspect.get());

            let cx = w / 2.0;
            let cy = h / 2.0;
            let min_dim = view_w.min(view_h);
            let rx = min_dim * 0.28;
            let ry = min_dim * 0.38;

            let (red, green, blue, alpha) = status_style(status, active);

            let _ = cr.save();
            cr.translate(cx, cy);
            cr.scale(rx, ry);
            cr.arc(0.0, 0.0, 1.0, 0.0, 2.0 * std::f64::consts::PI);
            let _ = cr.restore();

            cr.set_source_rgba(red, green, blue, alpha * 0.08);
            let _ = cr.fill_preserve();

            cr.set_source_rgba(red, green, blue, alpha);
            cr.set_line_width(2.5);
            let _ = cr.stroke();

            let bracket_len = min_dim * 0.04;
            let left = cx - rx;
            let right = cx + rx;
            let top = cy - ry;
            let bottom = cy + ry;

            cr.set_source_rgba(red, green, blue, alpha);
            cr.set_line_width(2.5);

            for (bx, by, dx, dy) in [
                (left, top, 1.0, 1.0),
                (right, top, -1.0, 1.0),
                (left, bottom, 1.0, -1.0),
                (right, bottom, -1.0, -1.0),
            ] {
                cr.move_to(bx, by + dy * bracket_len);
                cr.line_to(bx, by);
                cr.line_to(bx + dx * bracket_len, by);
                let _ = cr.stroke();
            }

            if active {
                // Pango, unlike Cairo's toy text API, falls back to other fonts for scripts the
                // default face lacks, so translated labels (such as CJK) render instead of boxes.
                let layout = area.create_pango_layout(Some(status_label(status)));
                let mut font = gtk4::pango::FontDescription::new();
                font.set_weight(gtk4::pango::Weight::Semibold);
                font.set_absolute_size(min_dim * 0.035 * f64::from(gtk4::pango::SCALE));
                layout.set_font_description(Some(&font));
                let (_, logical) = layout.pixel_extents();
                cr.move_to(
                    cx - f64::from(logical.width()) / 2.0,
                    bottom + min_dim * 0.06
                        - f64::from(layout.baseline()) / f64::from(gtk4::pango::SCALE),
                );
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
                pangocairo::functions::show_layout(cr, &layout);
            }
        });
        overlay.add_overlay(&guide);

        let error_label = gtk4::Label::new(None);
        error_label.set_wrap(true);
        error_label.set_justify(gtk4::Justification::Center);
        error_label.set_halign(gtk4::Align::Center);
        error_label.set_valign(gtk4::Align::Center);
        error_label.set_margin_start(24);
        error_label.set_margin_end(24);
        error_label.add_css_class("error");
        error_label.set_visible(false);
        overlay.add_overlay(&error_label);

        let aspect_frame = gtk4::AspectFrame::new(0.5, 0.5, 4.0 / 3.0, false);
        aspect_frame.set_child(Some(&overlay));

        Self {
            picture,
            guide,
            rx: Rc::new(RefCell::new(rx)),
            thread_handle: RefCell::new(thread_handle),
            stop_flag,
            face_status,
            is_active,
            frame_aspect,
            aspect_frame,
            timer: Rc::new(RefCell::new(None)),
            error_label,
            open_error: RefCell::new(open_error),
        }
    }

    pub fn set_face_status(&self, status: CaptureStatus) {
        *self.face_status.borrow_mut() = status;
        self.guide.queue_draw();
    }

    pub fn set_active(&self, active: bool) {
        *self.is_active.borrow_mut() = active;
        self.guide.queue_draw();
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        self.stop_pump();
        if let Some(handle) = self.thread_handle.borrow_mut().take() {
            thread::spawn(move || {
                let _ = handle.join();
            });
        }
    }

    /// Resolves once the camera is free for another owner, such as `gazed`. A camera that is
    /// still opening can take many seconds, so the wait must not run on the GTK main loop.
    pub fn stop_and_release(&self) -> impl Future<Output = ()> + use<> {
        self.stop_flag.store(true, Ordering::Relaxed);
        self.stop_pump();
        join_in_background(self.thread_handle.borrow_mut().take())
    }

    fn stop_pump(&self) {
        if let Some(source) = self.timer.borrow_mut().take() {
            source.remove();
        }
    }

    pub fn start(&self) {
        // Guidance-only feeds (such as IR) have no capture thread to pump.
        let Some(rx) = self.rx.borrow_mut().take() else {
            return;
        };
        let open_error = self.open_error.borrow_mut().take();

        let source = glib::timeout_add_local(
            std::time::Duration::from_millis(33),
            glib::clone!(
                #[strong(rename_to = picture)]
                self.picture,
                #[strong(rename_to = frame_aspect)]
                self.frame_aspect,
                #[strong(rename_to = aspect_frame)]
                self.aspect_frame,
                #[strong(rename_to = timer)]
                self.timer,
                #[strong(rename_to = error_label)]
                self.error_label,
                #[strong(rename_to = guide)]
                self.guide,
                move || {
                    let mut newest = None;
                    let mut ended = false;
                    loop {
                        match rx.try_recv() {
                            Ok(frame) => newest = Some(frame),
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => {
                                ended = true;
                                break;
                            }
                        }
                    }
                    if let Some(frame) = newest {
                        let bytes = glib::Bytes::from(&frame.rgb_bytes);
                        let texture = gdk::MemoryTexture::new(
                            frame.width,
                            frame.height,
                            gdk::MemoryFormat::R8g8b8,
                            &bytes,
                            (frame.width * 3) as usize,
                        );
                        update_aspect(&frame_aspect, &aspect_frame, frame.width, frame.height);
                        picture.set_paintable(Some(&texture));
                    }
                    if ended {
                        if let Some(Ok(message)) = open_error.as_ref().map(|rx| rx.try_recv()) {
                            error_label.set_text(&trf(
                                "The camera could not be opened: {error}",
                                &[("error", &message)],
                            ));
                            error_label.set_visible(true);
                            guide.set_visible(false);
                        }
                        let _ = timer.borrow_mut().take();
                        return glib::ControlFlow::Break;
                    }
                    glib::ControlFlow::Continue
                }
            ),
        );
        *self.timer.borrow_mut() = Some(source);
    }

    pub fn show_remote_frame(&self, jpeg: &[u8]) {
        let texture = match gdk::Texture::from_bytes(&glib::Bytes::from(jpeg)) {
            Ok(texture) => texture,
            Err(err) => {
                error!(%err, "Decoding an enrollment preview frame failed");
                return;
            }
        };

        update_aspect(
            &self.frame_aspect,
            &self.aspect_frame,
            texture.width(),
            texture.height(),
        );
        self.picture.set_paintable(Some(&texture));
        self.picture.set_visible(true);
        self.error_label.set_visible(false);
        self.guide.set_visible(true);
    }

    pub fn hide_frame(&self) {
        self.picture.set_paintable(gdk::Paintable::NONE);
        self.picture.set_visible(false);
    }
}

pub fn build_camera_widget(feed: &CameraFeed) -> gtk4::AspectFrame {
    let aspect_frame = feed.aspect_frame.clone();
    aspect_frame.set_hexpand(true);
    aspect_frame.set_vexpand(true);
    aspect_frame
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_for_a_slow_camera_keeps_the_main_loop_running() {
        let context = glib::MainContext::new();
        let ticks = Rc::new(Cell::new(0));
        let slow = thread::spawn(|| thread::sleep(std::time::Duration::from_millis(300)));
        context
            .with_thread_default(|| {
                let counter = ticks.clone();
                context.block_on(async move {
                    let released = join_in_background(Some(slow));
                    let ticking = async {
                        loop {
                            glib::timeout_future(std::time::Duration::from_millis(10)).await;
                            counter.set(counter.get() + 1);
                        }
                    };
                    futures::pin_mut!(released, ticking);
                    futures::future::select(released, ticking).await;
                });
            })
            .unwrap();
        assert!(ticks.get() > 3, "the main loop ran {} times", ticks.get());
    }

    #[test]
    fn aspect_ratio_follows_width_over_height() {
        assert_eq!(aspect_ratio(640, 480), Some(640.0 / 480.0));
        assert_eq!(aspect_ratio(1920, 1080), Some(1920.0 / 1080.0));
    }

    #[test]
    fn aspect_ratio_rejects_non_positive_heights() {
        assert_eq!(aspect_ratio(640, 0), None);
        assert_eq!(aspect_ratio(640, -1), None);
    }

    #[test]
    fn bgr_pixels_become_rgb_and_lengths_are_preserved() {
        let mut bytes = vec![10u8, 20, 30, 40, 50, 60];
        bgr_to_rgb(&mut bytes);
        assert_eq!(bytes, vec![30u8, 20, 10, 60, 50, 40]);
    }

    #[test]
    fn bgr_swap_ignores_a_trailing_partial_pixel() {
        let mut bytes = vec![1u8, 2, 3, 4, 99];
        bgr_to_rgb(&mut bytes);
        assert_eq!(bytes, vec![3u8, 2, 1, 4, 99]);
    }

    #[test]
    fn overlay_letterboxes_to_the_frame_aspect() {
        // The widget is wider than the frame, so height limits the view.
        assert_eq!(
            overlay_view_size(800.0, 400.0, 4.0 / 3.0),
            (400.0 * (4.0 / 3.0), 400.0)
        );
        // The widget is taller than the frame, so width limits the view.
        assert_eq!(
            overlay_view_size(400.0, 800.0, 4.0 / 3.0),
            (400.0, 400.0 / (4.0 / 3.0))
        );
        // Until the aspect ratio is known, use the whole widget.
        assert_eq!(overlay_view_size(800.0, 600.0, 0.0), (800.0, 600.0));
    }

    #[test]
    fn inactive_status_is_always_grey() {
        for status in [
            CaptureStatus::NoFace,
            CaptureStatus::Ready,
            CaptureStatus::TooDark,
            CaptureStatus::Unused,
        ] {
            assert_eq!(status_style(status, false), (0.6, 0.6, 0.6, 0.4));
        }
    }

    #[test]
    fn status_colors_distinguish_guidance_from_ready() {
        assert_eq!(
            status_style(CaptureStatus::NoFace, true),
            (0.6, 0.6, 0.6, 0.5)
        );
        assert_eq!(
            status_style(CaptureStatus::TooDark, true),
            (1.0, 0.8, 0.2, 0.7)
        );
        assert_eq!(
            status_style(CaptureStatus::Ready, true),
            (0.2, 0.9, 0.4, 0.85)
        );
        assert_eq!(
            status_style(CaptureStatus::Usable, true),
            status_style(CaptureStatus::Ready, true)
        );
    }

    #[test]
    fn every_status_has_a_user_facing_label() {
        assert_eq!(status_label(CaptureStatus::NoFace), "No Face");
        assert_eq!(status_label(CaptureStatus::TooDark), "Need More Light");
        assert_eq!(status_label(CaptureStatus::NotCentered), "Not Centered");
        assert_eq!(status_label(CaptureStatus::Clipped), "Face Clipped");
        assert_eq!(status_label(CaptureStatus::TooFar), "Come Closer");
        assert_eq!(status_label(CaptureStatus::TooClose), "Back Up");
        assert_eq!(status_label(CaptureStatus::Ready), "Ready");
        assert_eq!(status_label(CaptureStatus::Usable), "Ready");
    }
}
