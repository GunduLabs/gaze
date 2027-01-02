// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::camera::{CameraFeed, build_camera_widget};
use crate::i18n::{tr, trf};
use futures::StreamExt;
use gaze_core::config::{CameraConfig, CameraSources, DEFAULT_RGB_CAMERA};
use gaze_core::dbus::{EnrollPrompt, GazeProxy};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

const PREVIEW_GRACE: Duration = Duration::from_secs(10);

async fn wait_for_daemon_loss(proxy: &GazeProxy<'_>) {
    let inner = proxy.inner();
    let Ok(bus) = zbus::fdo::DBusProxy::new(inner.connection()).await else {
        return;
    };
    loop {
        if !bus
            .name_has_owner(inner.destination().clone())
            .await
            .unwrap_or(false)
        {
            return;
        }
        glib::timeout_future(Duration::from_secs(1)).await;
    }
}

fn camera_system_label(index: usize) -> String {
    match index {
        0 => tr("Main cameras").to_string(),
        index => trf("Fallback cameras {index}", &[("index", &index.to_string())]),
    }
}

pub struct CameraSetup {
    pub device: CameraSources,
    pub is_ir: bool,
    pub systems: usize,
}

impl CameraSetup {
    pub fn from_config(cameras: &CameraConfig) -> Self {
        let (device, is_ir) = gaze_vision::camera::preferred_capture_source(cameras);
        Self {
            device,
            is_ir,
            systems: cameras.systems().len(),
        }
    }

    pub fn fallback() -> Self {
        Self {
            device: DEFAULT_RGB_CAMERA.into(),
            is_ir: false,
            systems: 1,
        }
    }
}

/// Begin warming the camera before the enrollment authorization dialog appears.
pub fn prepare_camera_feed(camera: &CameraSetup) -> CameraFeed {
    let feed = if camera.is_ir {
        CameraFeed::new_guidance_only()
    } else {
        CameraFeed::new(&camera.device)
    };
    feed.start();
    feed
}

pub fn show_capture_dialog(
    parent: &impl IsA<gtk4::Widget>,
    username: &str,
    face_name: Option<&str>,
    proxy: &Rc<GazeProxy<'static>>,
    camera: &CameraSetup,
    feed: CameraFeed,
    on_done: impl Fn() + 'static,
) {
    let is_ir = camera.is_ir;

    let feed = Rc::new(feed);
    let on_done = Rc::new(on_done);

    let is_refine = face_name.is_some();

    let dialog = libadwaita::Window::new();
    crate::window::close_on_escape(&dialog);
    let title = match face_name {
        Some(name) => trf("Improve “{name}”", &[("name", name)]),
        None => tr("Add Face").to_string(),
    };
    dialog.set_title(Some(&title));
    dialog.set_default_size(500, if is_refine { 450 } else { 530 });
    dialog.set_modal(true);
    dialog.set_transient_for(
        parent
            .root()
            .and_then(|r| r.downcast::<gtk4::Window>().ok())
            .as_ref(),
    );

    let content = libadwaita::ToolbarView::new();
    let header = libadwaita::HeaderBar::new();
    content.add_top_bar(&header);

    let body = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
    body.set_margin_start(18);
    body.set_margin_end(18);
    body.set_margin_top(12);
    body.set_margin_bottom(18);

    let camera_kind = if is_ir {
        tr("Infrared camera")
    } else {
        tr("RGB camera")
    };
    let camera_mode = gtk4::Label::new(Some(if is_ir {
        tr("Infrared camera · preview starts when capture does")
    } else {
        camera_kind
    }));
    camera_mode.add_css_class("caption");
    camera_mode.add_css_class("dim-label");
    camera_mode.set_halign(gtk4::Align::Start);
    body.append(&camera_mode);

    let resolved_face = Rc::new(RefCell::new(face_name.unwrap_or("default").to_string()));
    let existing_face_names = Rc::new(RefCell::new(HashSet::<String>::new()));
    let enrollment_completed = Rc::new(Cell::new(false));
    let enrollment_task = Rc::new(RefCell::new(None::<futures::future::AbortHandle>));
    let cancel_prompt = Rc::new(RefCell::new(None::<libadwaita::MessageDialog>));
    let mut face_name_entry: Option<libadwaita::EntryRow> = None;

    let name_hint = gtk4::Label::new(Some(tr("A face with this name already exists")));
    name_hint.add_css_class("caption");
    name_hint.add_css_class("error");
    name_hint.set_halign(gtk4::Align::Start);
    name_hint.set_visible(false);

    if !is_refine {
        let entry = libadwaita::EntryRow::new();
        entry.set_title(tr("Face name"));
        entry.set_text("default");
        let group = libadwaita::PreferencesGroup::new();
        group.add(&entry);
        body.append(&group);
        body.append(&name_hint);
        face_name_entry = Some(entry.clone());

        let rf = resolved_face.clone();
        entry.connect_changed(move |e| {
            let name = e.text().trim().to_string();
            *rf.borrow_mut() = name.clone();
        });
    }

    let selected_system = Rc::new(Cell::new(0u32));
    let mut system_row: Option<libadwaita::ComboRow> = None;
    if camera.systems > 1 {
        let labels = (0..camera.systems)
            .map(camera_system_label)
            .collect::<Vec<_>>();
        let model = gtk4::StringList::new(&labels.iter().map(String::as_str).collect::<Vec<_>>());
        let row = libadwaita::ComboRow::new();
        row.set_title(tr("Camera"));
        row.set_model(Some(&model));
        let group = libadwaita::PreferencesGroup::new();
        group.add(&row);
        body.append(&group);
        row.connect_selected_notify(glib::clone!(
            #[strong]
            selected_system,
            #[strong]
            feed,
            #[strong]
            camera_mode,
            move |row| {
                selected_system.set(row.selected());
                feed.stop();
                feed.hide_frame();
                camera_mode.set_text(&trf(
                    "{camera} · preview starts when capture does",
                    &[("camera", &camera_system_label(row.selected() as usize))],
                ));
            }
        ));
        system_row = Some(row);
    }

    let cam_widget = build_camera_widget(&feed);
    cam_widget.set_height_request(320);
    if is_ir {
        feed.picture.set_visible(false);
    }
    let cam_frame = gtk4::Frame::new(None);
    cam_frame.set_child(Some(&cam_widget));
    cam_frame.set_vexpand(true);
    cam_frame.add_css_class("camera-frame");
    cam_frame.set_overflow(gtk4::Overflow::Hidden);
    body.append(&cam_frame);

    let prompt_label = gtk4::Label::new(None);
    prompt_label.add_css_class("title-3");
    prompt_label.set_wrap(true);
    prompt_label.set_justify(gtk4::Justification::Center);
    prompt_label.set_visible(false);
    body.append(&prompt_label);

    let progress_label = gtk4::Label::new(None);
    progress_label.add_css_class("dim-label");
    progress_label.set_margin_bottom(2);
    progress_label.set_visible(false);
    body.append(&progress_label);

    let progress = gtk4::ProgressBar::new();
    progress.set_visible(false);
    body.append(&progress);

    let start_btn = gtk4::Button::with_label(tr("Start Capture"));
    start_btn.add_css_class("suggested-action");
    start_btn.add_css_class("pill");
    start_btn.set_halign(gtk4::Align::Center);
    start_btn.set_sensitive(is_refine);
    body.append(&start_btn);
    let done_btn = gtk4::Button::with_label(tr("Done — test recognition next"));
    done_btn.add_css_class("suggested-action");
    done_btn.add_css_class("pill");
    done_btn.set_halign(gtk4::Align::Center);
    done_btn.set_visible(false);
    body.append(&done_btn);
    done_btn.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        move |_| dialog.close()
    ));

    if let Some(entry) = face_name_entry.as_ref() {
        let start_btn_for_validation = start_btn.clone();
        let existing_face_names = existing_face_names.clone();
        let name_hint = name_hint.clone();
        entry.connect_changed(move |e| {
            let name = e.text().trim().to_string();
            let taken = existing_face_names.borrow().contains(&name);
            name_hint.set_visible(taken);
            let valid = !name.is_empty() && !taken;
            start_btn_for_validation.set_sensitive(valid);
        });
    }

    let stop_btn = gtk4::Button::with_label(tr("Cancel"));
    stop_btn.add_css_class("destructive-action");
    stop_btn.add_css_class("pill");
    stop_btn.set_halign(gtk4::Align::Center);
    stop_btn.set_visible(false);
    body.append(&stop_btn);

    let show_cancel_confirmation = Rc::new(glib::clone!(
        #[strong]
        enrollment_task,
        #[strong]
        proxy,
        #[strong]
        feed,
        #[strong]
        cancel_prompt,
        #[weak]
        stop_btn,
        move |parent: gtk4::Window| {
            if let Some(open) = cancel_prompt.borrow().as_ref() {
                open.present();
                return;
            }
            let confirm = libadwaita::MessageDialog::builder()
                .heading(tr("Cancel Enrollment?"))
                .body(tr("This will discard any partial captures."))
                .transient_for(&parent)
                .build();

            confirm.add_response("resume", tr("Resume"));
            confirm.add_response("discard", tr("Discard"));
            confirm.set_response_appearance("discard", libadwaita::ResponseAppearance::Destructive);

            confirm.connect_response(
                None,
                glib::clone!(
                    #[strong]
                    proxy,
                    #[strong]
                    feed,
                    #[strong]
                    enrollment_task,
                    #[strong]
                    cancel_prompt,
                    #[weak]
                    parent,
                    #[weak]
                    stop_btn,
                    move |c, response| {
                        cancel_prompt.borrow_mut().take();
                        if response == "discard" {
                            if let Some(task) = enrollment_task.borrow_mut().take() {
                                task.abort();
                            }
                            stop_btn.set_visible(false);
                            glib::MainContext::default().spawn_local(glib::clone!(
                                #[strong]
                                proxy,
                                async move {
                                    let _ = proxy.enroll_stop().await;
                                    let _ = proxy.release().await;
                                }
                            ));
                            feed.stop();
                            parent.close();
                        }
                        c.close();
                    }
                ),
            );
            confirm.present();
            *cancel_prompt.borrow_mut() = Some(confirm);
        }
    ));

    content.set_content(Some(&body));
    dialog.set_content(Some(&content));

    let username = username.to_string();

    if !is_refine {
        glib::MainContext::default().spawn_local(glib::clone!(
            #[weak]
            start_btn,
            #[strong]
            proxy,
            #[strong]
            username,
            #[strong]
            resolved_face,
            #[strong]
            existing_face_names,
            #[strong]
            face_name_entry,
            #[strong]
            name_hint,
            async move {
                if let Ok(faces) = proxy.list_faces(&username).await {
                    let mut names = existing_face_names.borrow_mut();
                    names.clear();
                    names.extend(faces.into_iter().map(|(name, _, _, _)| name));
                }

                let mut current_name = resolved_face.borrow().trim().to_string();
                let default_taken = current_name == "default"
                    && existing_face_names.borrow().contains(&current_name);
                if default_taken {
                    let free = (2..)
                        .map(|n| format!("face-{n}"))
                        .find(|candidate| !existing_face_names.borrow().contains(candidate));
                    if let (Some(free), Some(entry)) = (free, face_name_entry.as_ref()) {
                        entry.set_text(&free);
                        current_name = free;
                    }
                }
                let taken = existing_face_names.borrow().contains(&current_name);
                name_hint.set_visible(taken);
                let valid = !current_name.is_empty() && !taken;
                start_btn.set_sensitive(valid);
            }
        ));
    }

    start_btn.connect_clicked(glib::clone!(
        #[weak]
        done_btn,
        #[strong]
        selected_system,
        #[strong]
        system_row,
        #[strong]
        face_name_entry,
        #[strong]
        cancel_prompt,
        #[strong]
        username,
        #[strong]
        enrollment_task,
        #[weak]
        stop_btn,
        #[weak]
        prompt_label,
        #[weak]
        progress,
        #[weak]
        progress_label,
        #[strong]
        proxy,
        #[strong]
        resolved_face,
        #[strong]
        on_done,
        #[strong]
        feed,
        #[strong]
        camera_mode,
        #[strong]
        enrollment_completed,
        move |btn| {
            // `gazed` captures from the backing V4L2 node, so pause even a PipeWire preview
            // before starting enrollment.
            let camera_released = feed.stop_and_release();
            feed.hide_frame();
            camera_mode.set_text(&trf("{camera} · starting capture", &[("camera", camera_kind)]));

            btn.set_visible(false);
            stop_btn.set_visible(true);
            prompt_label.set_visible(true);
            progress_label.set_visible(true);
            progress.set_visible(true);
            prompt_label.set_text(tr("Starting enrollment…"));

            let preview_live = Rc::new(Cell::new(false));
            let face_name = resolved_face.borrow().clone();
            let camera_system = selected_system.get();
            let set_inputs_sensitive = glib::clone!(
                #[strong]
                system_row,
                #[strong]
                face_name_entry,
                move |sensitive: bool| {
                    if let Some(row) = system_row.as_ref() {
                        row.set_sensitive(sensitive);
                    }
                    if let Some(entry) = face_name_entry.as_ref() {
                        entry.set_sensitive(sensitive);
                    }
                }
            );
            set_inputs_sensitive(false);
            let (abort, registration) = futures::future::AbortHandle::new_pair();
            *enrollment_task.borrow_mut() = Some(abort);

            let task = glib::clone!(
                #[weak]
                done_btn,
                #[weak(rename_to = start_btn)]
                btn,
                #[strong]
                username,
                #[strong]
                proxy,
                #[strong]
                camera_mode,
                #[strong]
                preview_live,
                #[strong]
                cancel_prompt,
                #[weak]
                progress,
                #[weak]
                progress_label,
                #[weak]
                prompt_label,
                #[weak]
                stop_btn,
                #[strong]
                on_done,
                #[strong]
                feed,
                #[strong]
                enrollment_completed,
                async move {
                    // An answer to this prompt can no longer discard anything once capture ends.
                    let dismiss_cancel_prompt = || {
                        let prompt = cancel_prompt.borrow_mut().take();
                        if let Some(prompt) = prompt {
                            prompt.close();
                        }
                    };
                    let start_failed = |message: &str| {
                        dismiss_cancel_prompt();
                        prompt_label.set_text(message);
                        start_btn.set_visible(true);
                        stop_btn.set_visible(false);
                        progress.set_visible(false);
                        progress_label.set_visible(false);
                        camera_mode.set_text(camera_kind);
                        set_inputs_sensitive(true);
                    };
                    let mut enroll_stream = match proxy.receive_enroll_status().await {
                        Ok(s) => s,
                        Err(_) => {
                            start_failed(tr("Failed to connect to enrollment stream. Try again."));
                            return;
                        }
                    };

                    let mut capture_stream = match proxy.receive_face_status().await {
                        Ok(s) => s,
                        Err(_) => {
                            start_failed(tr("Failed to connect to capture stream. Try again."));
                            return;
                        }
                    };

                    let mut preview_stream = proxy.receive_preview_frame().await.ok();

                    camera_released.await;

                    // Claim only when capture starts, not while the name-entry dialog is idle.
                    if let Err(err) = proxy.claim(&username).await {
                        start_failed(&trf("Could not claim camera: {error}. Try again.", &[("error", &gaze_core::dbus::dbus_error_message(&err))]));
                        return;
                    }
                    let started = if camera_system == 0 {
                        proxy.enroll_start(&face_name).await
                    } else {
                        proxy.enroll_start_on(&face_name, camera_system).await
                    };
                    if let Err(err) = started {
                        start_failed(&trf(
                            "Could not start enrollment: {error}",
                            &[("error", &gaze_core::dbus::dbus_error_message(&err))],
                        ));
                        let _ = proxy.release().await;
                        return;
                    }

                    let mut retryable = false;
                    let preview_grace = glib::timeout_future(PREVIEW_GRACE);
                    let mut preview_grace_elapsed = false;
                    let deadline = glib::timeout_future(gaze_core::dbus::ENROLLMENT_CLIENT_DEADLINE);
                    let owner_lost = wait_for_daemon_loss(&proxy);
                    futures::pin_mut!(deadline, owner_lost, preview_grace);
                    loop {
                        tokio::select! {
                            _ = &mut preview_grace, if !preview_grace_elapsed => {
                                preview_grace_elapsed = true;
                                if !preview_live.get() {
                                    feed.set_active(true);
                                    camera_mode.set_text(&trf(
                                        "{camera} · live preview unavailable, look at the camera",
                                        &[("camera", camera_kind)],
                                    ));
                                }
                            }
                            _ = &mut deadline => {
                                prompt_label.set_text(tr("Enrollment timed out. Close this window and try again."));
                                break;
                            }
                            _ = &mut owner_lost => {
                                prompt_label.set_text(tr("Lost contact with the Gaze daemon. Close this window and try again."));
                                break;
                            }
                            Some(signal) = enroll_stream.next() => {
                                if let Ok(args) = signal.args() {
                                    let prog = *args.progress();
                                    let max = *args.max();
                                    let raw_msg = *args.msg();
                                    let time_remaining = *args.time_remaining();
                                    let is_done = *args.is_done();

                                    let display_msg = tr(raw_msg.as_ref()).to_string();

                                    if time_remaining > 0.0 {
                                        prompt_label.set_text(&format!("{} [{:.1}s]", display_msg, time_remaining));
                                    } else {
                                        prompt_label.set_text(&display_msg);
                                    }

                                    if max > 0 {
                                        let frac = prog as f64 / max as f64;
                                        progress.set_fraction(frac);
                                        progress_label.set_text(&format!("{}/{}", prog, max));
                                    }

                                    if matches!(raw_msg, EnrollPrompt::DbFailed | EnrollPrompt::CameraFailed | EnrollPrompt::Cancelled) {
                                        prompt_label.set_text(tr(raw_msg.as_ref()));
                                        stop_btn.set_visible(false);
                                        retryable = true;
                                        break;
                                    }

                                    if is_done && raw_msg == EnrollPrompt::Completed {
                                        enrollment_completed.set(true);
                                        prompt_label.set_text(tr("Face saved. Use Test in the main window, then check desktop integration."));
                                        prompt_label.set_wrap(true);
                                        done_btn.set_visible(true);
                                        stop_btn.set_visible(false);
                                        on_done();
                                        break;
                                    }

                                    if is_done {
                                        prompt_label.set_text(tr("Enrollment finished without saving."));
                                        stop_btn.set_visible(false);
                                        retryable = true;
                                        break;
                                    }
                                }
                            }
                            Some(signal) = capture_stream.next() => {
                                if let Ok(args) = signal.args() {
                                    let status = *args.status();
                                    feed.set_face_status(status);
                                }
                            }
                            Some(signal) = async { preview_stream.as_mut()?.next().await } => {
                                if let Ok(args) = signal.args() {
                                    if !preview_live.replace(true) {
                                        feed.set_active(true);
                                        camera_mode.set_text(camera_kind);
                                    }
                                    feed.show_remote_frame(args.jpeg());
                                }
                            }
                            else => {
                                prompt_label.set_text(tr("Lost contact with the Gaze daemon."));
                                stop_btn.set_visible(false);
                                break;
                            }
                        }
                    }

                    dismiss_cancel_prompt();
                    stop_btn.set_visible(false);
                    feed.stop();
                    let _ = proxy.enroll_stop().await;
                    let _ = proxy.release().await;
                    if retryable {
                        set_inputs_sensitive(true);
                        progress.set_visible(false);
                        progress.set_fraction(0.0);
                        progress_label.set_visible(false);
                        progress_label.set_text("");
                        start_btn.set_label(tr("Try Again"));
                        start_btn.set_visible(true);
                    }
                }
            );
            glib::MainContext::default().spawn_local(async move {
                let _ = futures::future::Abortable::new(task, registration).await;
            });
        }
    ));

    stop_btn.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        #[strong]
        show_cancel_confirmation,
        move |_| {
            show_cancel_confirmation(dialog.upcast());
        }
    ));

    dialog.connect_close_request(glib::clone!(
        #[strong]
        enrollment_task,
        #[strong]
        feed,
        #[strong]
        on_done,
        #[strong]
        proxy,
        #[strong]
        show_cancel_confirmation,
        #[strong]
        enrollment_completed,
        move |dialog| {
            if stop_btn.get_visible() && !enrollment_completed.get() {
                show_cancel_confirmation(dialog.clone().upcast());
                glib::Propagation::Stop
            } else {
                if let Some(task) = enrollment_task.borrow_mut().take() {
                    task.abort();
                }
                glib::MainContext::default().spawn_local(glib::clone!(
                    #[strong]
                    proxy,
                    async move {
                        let _ = proxy.enroll_stop().await;
                        let _ = proxy.release().await;
                    }
                ));
                feed.stop();
                on_done();
                glib::Propagation::Proceed
            }
        }
    ));

    dialog.present();
}

#[cfg(test)]
mod tests {
    use super::*;
    use gaze_core::config::CameraConfig;

    #[test]
    fn camera_systems_are_labelled_main_then_by_fallback_order() {
        assert_eq!(camera_system_label(0), "Main cameras");
        assert_eq!(camera_system_label(2), "Fallback cameras 2");
    }

    #[test]
    fn fallback_is_the_default_rgb_camera() {
        let setup = CameraSetup::fallback();
        assert_eq!(setup.device, DEFAULT_RGB_CAMERA.into());
        assert!(!setup.is_ir);
    }

    #[test]
    fn from_config_preserves_rgb_fallbacks_for_the_preview() {
        let cameras = CameraConfig {
            rgb: CameraSources::Ordered(vec!["usb:046d:081b".into(), "primary".into()]),
            ..CameraConfig::default()
        };
        let setup = CameraSetup::from_config(&cameras);
        assert_eq!(setup.device, cameras.rgb);
        assert!(!setup.is_ir);
        assert_eq!(setup.systems, 1);
    }

    #[test]
    fn from_config_counts_the_fallback_cameras_for_the_picker() {
        let cameras = CameraConfig {
            fallback: vec![gaze_core::config::CameraSystem {
                rgb: "usb:045e:0991".into(),
                ir: String::new(),
                ir_frame_width: None,
                ir_frame_height: None,
                emitter_enabled: false,
                ir_source_marker: None,
                ir_source_driver: None,
            }],
            ..CameraConfig::default()
        };
        assert_eq!(CameraSetup::from_config(&cameras).systems, 2);
    }

    #[test]
    fn from_config_prefers_rgb_but_honours_ir_only_configs() {
        let rgb = CameraConfig {
            rgb: "/dev/video0".into(),
            ..CameraConfig::default()
        };
        let (device, is_ir) = gaze_vision::camera::preferred_capture_source(&rgb);
        assert_eq!(CameraSetup::from_config(&rgb).device, device);
        assert_eq!(CameraSetup::from_config(&rgb).is_ir, is_ir);

        let ir_only = CameraConfig {
            rgb: "".into(),
            ir: "/dev/video2".to_string(),
            emitter_enabled: true,
            ..CameraConfig::default()
        };
        // This should also work in CI, where no physical camera nodes may be available.
        let setup = CameraSetup::from_config(&ir_only);
        assert_eq!(
            setup.device,
            gaze_vision::camera::preferred_capture_source(&ir_only).0
        );
    }
}
