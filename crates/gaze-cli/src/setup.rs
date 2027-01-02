// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use console::Term;
use dialoguer::{Confirm, Input, Select, theme::ColorfulTheme};
use gaze_core::{config::Config, dbus::GazeProxy};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

/// Read a frame without enrolling or changing settings. Release the camera before continuing.
pub async fn check_cameras(config: &Config) -> anyhow::Result<()> {
    let cameras = config.cameras.clone();
    anyhow::ensure!(
        !cameras.rgb.is_empty() || !cameras.ir.is_empty(),
        "No camera selected. Choose a color or infrared camera in Settings"
    );
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = stop.clone();
    let mut worker = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        use gaze_vision::camera::Camera;
        if !cameras.rgb.is_empty() {
            let mut camera = Camera::open_rgb(&cameras.rgb)?;
            anyhow::ensure!(
                camera.next_interruptible(&worker_stop).is_some(),
                "No frame received from the color camera"
            );
        }
        if !cameras.ir.is_empty() && !worker_stop.load(Ordering::Relaxed) {
            let mut camera = Camera::open_ir(&cameras.ir, cameras.ir_frame_size())?;
            anyhow::ensure!(
                camera.next_interruptible(&worker_stop).is_some(),
                "No frame received from the infrared camera"
            );
        }
        Ok(())
    });
    let result = tokio::time::timeout(Duration::from_secs(10), &mut worker).await;
    stop.store(true, Ordering::Relaxed);
    match result {
        Ok(result) => result??,
        Err(_) => anyhow::bail!(
            "Camera check timed out. Close other camera apps and check the privacy shutter"
        ),
    }
    Ok(())
}

pub async fn run(proxy: &GazeProxy<'_>) -> anyhow::Result<()> {
    let theme = ColorfulTheme::default();
    let user = crate::get_current_user();
    println!(
        "Gaze setup\n1. Check camera  →  2. Enroll  →  3. Test  →  4. Check desktop integration"
    );
    let mut delay_offered = false;
    loop {
        let (mut config, support) =
            gaze_core::dbus::load_config_with_keyring_from_daemon(proxy).await?;
        let offer = !delay_offered && start_delay_helps(&config, &current_desktop());
        delay_offered |= offer;
        if offer
            && Confirm::with_theme(&theme)
                .with_prompt("Wait 3 seconds after locking to give you time to step away")
                .default(true)
                .interact()?
        {
            proxy.authorize_settings().await?;
            let loaded = config.clone();
            config.auth.start_delay_ms = 3000;
            config.auth.start_delay_scope = "screen_lock".into();
            gaze_core::dbus::apply_config_changes_to_daemon(proxy, &loaded, &config, true).await?;
            println!("✓ Lock-screen delay saved; sudo and login prompts still start immediately.");
        }
        println!(
            "Color camera: {} | Infrared: {}",
            config.cameras.rgb,
            if config.cameras.ir.is_empty() {
                "None"
            } else {
                &config.cameras.ir
            }
        );
        let result = crate::run_busy(
            "Checking camera",
            "Checking that the selected cameras produce frames…".into(),
            crate::tui::Tone::Info,
            false,
            check_cameras(&config),
        )
        .await?;
        if let Err(error) = &result {
            eprintln!(
                "Camera check: {error}. Infrared access may require the daemon; enrollment will check it again."
            );
        }
        match Select::with_theme(&theme)
            .with_prompt("Camera setup")
            .items([
                "Continue to enrollment",
                "Choose cameras in settings",
                "Exit setup",
            ])
            .default(if result.is_ok() { 0 } else { 1 })
            .interact_opt()?
        {
            Some(0) => break,
            Some(1) => {
                proxy.authorize_settings().await?;
                crate::configure::run_config_wizard(&Term::stdout(), proxy, config, support).await?
            }
            _ => return Ok(()),
        }
    }
    let faces = match proxy.list_faces(&user).await {
        Ok(faces) => faces,
        Err(err) if gaze_core::dbus::dbus_is_file_not_found(&err) => Vec::new(),
        Err(err) => anyhow::bail!(
            "Could not list enrolled faces: {}",
            gaze_core::dbus::dbus_error_message(&err)
        ),
    };
    let has_faces = faces.iter().any(|(_, templates, _, _)| *templates > 0);
    if !has_faces
        || Confirm::with_theme(&theme)
            .with_prompt("Enroll another profile")
            .default(false)
            .interact()?
    {
        let suggested = if faces.is_empty() {
            "default".to_string()
        } else {
            (2..)
                .map(|n| format!("face-{n}"))
                .find(|name| !faces.iter().any(|face| &face.0 == name))
                .unwrap()
        };
        let name: String = Input::with_theme(&theme)
            .with_prompt("Profile name")
            .default(suggested)
            .validate_with(|name: &String| {
                if name.trim().is_empty() || faces.iter().any(|face| face.0 == name.trim()) {
                    Err("Use a new, non-empty profile name")
                } else {
                    Ok(())
                }
            })
            .interact_text()?;
        crate::handle_enroll(proxy, &user, name.trim(), 0, false, false).await?;
    }
    let recognized = test_recognition(proxy, &theme, &user).await?;
    println!("Checking desktop integration…");
    let healthy = crate::doctor::run(&user, false, crate::doctor::Output::Human).await?;
    println!("{}", conclusion(recognized, healthy)?);
    Ok(())
}

fn current_desktop() -> String {
    format!(
        "{} {}",
        std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
        std::env::var("DESKTOP_SESSION").unwrap_or_default()
    )
    .to_ascii_lowercase()
}

fn start_delay_helps(config: &Config, desktop: &str) -> bool {
    config.auth.start_delay_ms == 0
        && ["kde", "plasma", "hyprland"]
            .iter()
            .any(|name| desktop.contains(name))
}

async fn test_recognition(
    proxy: &GazeProxy<'_>,
    theme: &ColorfulTheme,
    user: &str,
) -> anyhow::Result<bool> {
    loop {
        match crate::handle_test(proxy, user, false, false, false).await {
            Ok(crate::TestOutcome::Recognized) => return Ok(true),
            Ok(crate::TestOutcome::Failed) => {}
            Ok(crate::TestOutcome::Cancelled) => crate::print_error("Face test cancelled"),
            Err(error) => crate::print_error(&format!("{error:#}")),
        }
        let choice = Select::with_theme(theme)
            .with_prompt("The face test did not pass")
            .items(["Try again", "Continue to desktop integration"])
            .default(0)
            .interact_opt()?;
        if choice != Some(0) {
            return Ok(false);
        }
    }
}

fn conclusion(recognized: bool, healthy: bool) -> anyhow::Result<&'static str> {
    match (recognized, healthy) {
        (true, true) => Ok(
            "Recognition works. Review any desktop instructions above before locking your screen; login and keyring unlock are separate optional settings.",
        ),
        (true, false) => anyhow::bail!(
            "Recognition works, but setup still needs attention. Resolve the checks above and run gaze setup again"
        ),
        (false, true) => anyhow::bail!(
            "Desktop integration is ready, but the face test did not pass. Run gaze test --verbose for details, or gaze refine-face PROFILE to add captures"
        ),
        (false, false) => anyhow::bail!(
            "The face test did not pass and setup still needs attention. Resolve the checks above and run gaze setup again"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_succeeds_only_when_the_face_test_and_every_check_pass() {
        assert!(conclusion(true, true).is_ok());
        for (recognized, healthy) in [(true, false), (false, true), (false, false)] {
            let error = conclusion(recognized, healthy).unwrap_err().to_string();
            assert_eq!(error.contains("Recognition works"), recognized, "{error}");
        }
    }

    #[test]
    fn the_start_delay_is_offered_only_where_the_locker_scans_at_once() {
        let mut config = Config::default();
        assert!(start_delay_helps(&config, "kde plasma"));
        assert!(start_delay_helps(&config, "hyprland "));
        assert!(!start_delay_helps(&config, "gnome gnome"));
        config.auth.start_delay_ms = 3000;
        assert!(!start_delay_helps(&config, "kde plasma"));
    }

    #[tokio::test]
    async fn camera_check_rejects_an_empty_configuration() {
        let mut config = Config::default();
        config.cameras.rgb = "".into();
        config.cameras.ir.clear();
        let error = check_cameras(&config).await.unwrap_err();
        assert!(error.to_string().contains("No camera selected"));
    }
}
