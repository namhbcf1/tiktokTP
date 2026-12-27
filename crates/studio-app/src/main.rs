#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod app;
mod embedded_payload;
mod gpui_shell;
mod obs_icons;
mod obs_model;
mod obs_widgets;
mod source_render;
mod updater;
mod win_preview;

use crate::app::{
    APP_WINDOW_TITLE, StudioLiteApp, app_window_title, resolve_project_root,
    run_headless_self_check,
};
use crate::win_preview::{
    attach_parent_console_if_needed, enable_per_monitor_dpi_awareness,
    focus_existing_window_titled, load_official_tiktok_icon,
};
use eframe::egui;
use std::path::PathBuf;
use std::sync::Arc;
use studio_core::bridge_client::{MAX_PROFILE_SLOTS, SingleInstanceLock, configure_profile_slot};

/// Parses `--profile=N` / `--profile N`. Accepted slots are exactly 1..=3.
fn parse_profile_arg<I: Iterator<Item = String>>(args: I) -> Result<Option<u8>, String> {
    let mut it = args.peekable();
    while let Some(arg) = it.next() {
        let raw = if let Some(v) = arg.strip_prefix("--profile=") {
            Some(v.to_owned())
        } else if arg == "--profile" {
            Some(
                it.next()
                    .ok_or_else(|| "--profile requires a slot number 1..=3".to_string())?,
            )
        } else {
            None
        };
        if let Some(raw) = raw {
            let cleaned = raw.trim().trim_start_matches(['p', 'P']);
            let slot = cleaned.parse::<u8>().map_err(|_| {
                format!(
                    "Invalid --profile value '{raw}'; allowed slots are 1..={MAX_PROFILE_SLOTS}"
                )
            })?;
            if !(1..=MAX_PROFILE_SLOTS).contains(&slot) {
                return Err(format!(
                    "Invalid --profile value '{raw}'; allowed slots are 1..={MAX_PROFILE_SLOTS}"
                ));
            }
            return Ok(Some(slot));
        }
    }
    Ok(None)
}

/// Applies isolated userdata for slots 2/3 before any worker, browser or bridge
/// threads are started. Slot 1 intentionally keeps the existing userdata root.
fn apply_profile_data_dir(project_root: &std::path::Path, slot: u8) -> Result<(), String> {
    configure_profile_slot(slot)?;
    if slot > 1 {
        let has_override =
            std::env::var_os("TTL_USERDATA_DIR").is_some_and(|value| !value.is_empty());
        if !has_override {
            let dir = project_root
                .join(".userdata")
                .join("profiles")
                .join(format!("p{slot}"));
            std::fs::create_dir_all(&dir).map_err(|err| {
                format!(
                    "Could not create profile slot {slot} data folder {}: {err}",
                    dir.display()
                )
            })?;
            // SAFETY: startup-only, called from main() before any threads are created.
            unsafe {
                std::env::set_var("TTL_USERDATA_DIR", &dir);
            }
        }
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    enable_per_monitor_dpi_awareness();
    // Hidden self-update helper entry. The downloaded `pending.exe` is started
    // with `--apply-update=<plan.json>`; it waits for this process to exit,
    // swaps the executable and relaunches it. Handle it before any UI, profile,
    // single-instance lock or self-check work starts.
    if let Some(plan) = std::env::args()
        .skip(1)
        .find_map(|a| a.strip_prefix("--apply-update=").map(str::to_owned))
    {
        updater::run_helper_cli(&plan);
    }
    let project_root = resolve_project_root();
    match parse_profile_arg(std::env::args().skip(1)) {
        Ok(Some(slot)) => {
            if let Err(err) = apply_profile_data_dir(&project_root, slot) {
                eprintln!("{err}");
                std::process::exit(2);
            }
        }
        Ok(None) => {}
        Err(err) => {
            attach_parent_console_if_needed();
            eprintln!("{err}");
            std::process::exit(2);
        }
    }
    let window_title = app_window_title();
    if std::env::args().any(|a| a == "--self-check") {
        attach_parent_console_if_needed();
        if let Err(err) = run_headless_self_check(&project_root) {
            eprintln!("SELF_CHECK_FAILED: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }

    // Default no-arg entry (and `--control`) is the GPUI Kit control center.
    // Explicit `--profile=N`, `--studio`, the screenshot harness and
    // `TTL_NO_CONTROL_CENTER=1` keep the existing egui studio path untouched.
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    if gpui_shell::wants_control_center(&cli_args) {
        if let Err(err) = gpui_shell::run(project_root.clone()) {
            attach_parent_console_if_needed();
            eprintln!("CONTROL_CENTER_FAILED: {err}");
            std::process::exit(3);
        }
        return Ok(());
    }

    let brand_icon = load_official_tiktok_icon(&project_root);
    let auto_shot = std::env::var("TTL_AUTO_SCREENSHOT_PATH")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let _instance_lock = if auto_shot.is_none() {
        let Some(lock) = SingleInstanceLock::try_acquire(&project_root) else {
            if !focus_existing_window_titled(&window_title)
                && window_title != APP_WINDOW_TITLE
                && !focus_existing_window_titled(APP_WINDOW_TITLE)
            {
                // Existing window may still be starting; nothing else to do.
            }
            return Ok(());
        };
        Some(lock)
    } else {
        None
    };
    studio_core::diagnostic_log::init(&project_root);
    let auto_open_modal = if auto_shot.is_some() {
        std::env::var("TTL_AUTO_OPEN_MODAL")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    } else {
        None
    };

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1220.0, 760.0])
        .with_min_inner_size([940.0, 600.0])
        .with_title(&window_title);
    if let Some(icon) = &brand_icon {
        viewport = viewport.with_icon(Arc::new(egui::IconData {
            rgba: icon.rgba.clone(),
            width: icon.width,
            height: icon.height,
        }));
    }
    if auto_shot.is_some() {
        viewport = viewport.with_active(false);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        &window_title,
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(StudioLiteApp::new(
                cc,
                project_root,
                brand_icon,
                auto_shot,
                auto_open_modal,
            )))
        }),
    )
    .inspect_err(|_| studio_core::diagnostic_log::error("app/window", "failed"))?;
    Ok(())
}

#[cfg(test)]
mod profile_cli_tests {
    use super::*;

    fn args(items: &[&str]) -> impl Iterator<Item = String> + use<> {
        items
            .iter()
            .map(|s| (*s).to_string())
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test]
    fn profile_argument_accepts_equals_and_space_forms() {
        assert_eq!(parse_profile_arg(args(&[])), Ok(None));
        assert_eq!(parse_profile_arg(args(&["--profile=1"])), Ok(Some(1)));
        assert_eq!(parse_profile_arg(args(&["--profile", "2"])), Ok(Some(2)));
        assert_eq!(parse_profile_arg(args(&["--profile=p3"])), Ok(Some(3)));
        assert_eq!(
            parse_profile_arg(args(&["--self-check", "--profile=2"])),
            Ok(Some(2))
        );
    }

    #[test]
    fn profile_argument_rejects_out_of_range_or_missing_slot() {
        assert!(parse_profile_arg(args(&["--profile=0"])).is_err());
        assert!(parse_profile_arg(args(&["--profile=4"])).is_err());
        assert!(parse_profile_arg(args(&["--profile=abc"])).is_err());
        assert!(parse_profile_arg(args(&["--profile"])).is_err());
    }
}
