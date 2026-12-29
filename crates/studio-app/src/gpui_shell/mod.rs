//! GPUI Kit control center — the default, user-facing entry point of tiktokTP.
//!
//! One clean dark window with three profile cards (P1..P3). Each card reflects
//! the real state of that profile's studio window (`tiktokTP [Pn]`) and opens
//! or focuses it. The studio itself (docks, preview canvas, bridge, audio) stays
//! on the existing egui path, launched as `tiktokTP.exe --profile=N`.

use crate::app::updates::{UpdateController, UpdateState, download_label, short_error};
use gpui_kit::component::{
    Disableable as _, Sizable as _, Theme, ThemeMode,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

/// How often the cards re-check which studio windows are alive.
const LIVE_TICK: Duration = Duration::from_millis(800);
const SLOTS: [u8; 3] = [1, 2, 3];

const PAGE_BG: u32 = 0x0b0d12;
const CARD_BG: u32 = 0x121722;
const CARD_BG_LIVE: u32 = 0x0f1b20;
const BORDER: u32 = 0x232b39;
const BORDER_LIVE: u32 = 0x1f5a63;
const TEXT: u32 = 0xf3f6fa;
const MUTED: u32 = 0x8b95a7;
const ACCENT: u32 = 0x25f4ee;
const ACCENT_SOFT: u32 = 0x0f2f34;
const OK: u32 = 0x34d399;
const OK_SOFT: u32 = 0x0f2a24;
const WARN: u32 = 0xfbbf24;
const WARN_SOFT: u32 = 0x2b2412;
const DANGER: u32 = 0xf87171;

/// `true` when this process should show the GPUI control center instead of the
/// egui studio. Explicit `--profile` launches, `--self-check`, the screenshot
/// harness and `--studio` always stay on the studio path.
pub fn wants_control_center(args: &[String]) -> bool {
    if args.iter().any(|a| a == "--control") {
        return true;
    }
    if args.iter().any(|a| {
        a == "--profile" || a.starts_with("--profile=") || a == "--studio" || a == "--egui"
    }) {
        return false;
    }
    let env_set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    !(env_set("TTL_AUTO_SCREENSHOT_PATH") || env_set("TTL_NO_CONTROL_CENTER"))
}

/// Opens the GPUI control center on the calling (main) thread. Blocks until
/// the window is closed.
pub fn run(project_root: PathBuf) -> Result<(), String> {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            Theme::update(cx, |theme| {
                theme.font_family = "Segoe UI".into();
            });
            let bounds = Bounds::centered(None, size(px(980.), px(650.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(880.), px(600.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("tiktokTP".into()),
                    appears_transparent: false,
                    traffic_light_position: None,
                }),
                ..Default::default()
            };
            let root = project_root.clone();
            open_window(options, cx, move |window, cx| {
                cx.new(|cx| ControlCenter::new(root.clone(), window, cx))
            })
            .detach_and_log_err(cx);
        });
    Ok(())
}

fn profile_window_title(slot: u8) -> String {
    // Must match `app_window_title()` in app/state/mod.rs ("tiktokTP [Pn]").
    format!("{} [P{slot}]", crate::app::APP_WINDOW_TITLE)
}

#[cfg(target_os = "windows")]
fn profile_window_running(slot: u8) -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn FindWindowW(class_name: *const u16, window_name: *const u16) -> isize;
    }
    let wide: Vec<u16> = profile_window_title(slot)
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is a live, NUL-terminated UTF-16 buffer for the duration of the call.
    unsafe { FindWindowW(std::ptr::null(), wide.as_ptr()) != 0 }
}

#[cfg(not(target_os = "windows"))]
fn profile_window_running(_slot: u8) -> bool {
    false
}

fn engine_label(project_root: &Path) -> Option<String> {
    studio_core::bridge_client::staged_runtime_version(project_root)
}

mod health;

struct ControlCenter {
    health: [health::Card; 3],
    startup: Option<std::process::Child>,
    project_root: PathBuf,
    running: [bool; 3],
    engine: Option<String>,
    error: Option<String>,
    updates: UpdateController,
}

impl ControlCenter {
    fn new(project_root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            project_root,
            health: Default::default(),
            startup: None,
            running: [false; 3],
            engine: None,
            error: None,
            updates: UpdateController::new(),
        };
        this.refresh();
        // Auto-check for a newer GitHub release in the background. The worker
        // only writes to a channel; the ticker below drains it without blocking.
        this.updates.start_check(None);
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(LIVE_TICK).await;
                let alive = this
                    .update_in(cx, |this, window, cx| {
                        let mut changed = this.refresh();
                        if this.updates.poll() {
                            changed = true;
                        }
                        if this.updates.take_restart_requested() {
                            // The verified update helper is already waiting for this
                            // process to exit, then it swaps the exe and relaunches.
                            window.remove_window();
                            cx.quit();
                            // Safety net if the platform loop lingers.
                            std::thread::spawn(|| {
                                std::thread::sleep(Duration::from_secs(4));
                                std::process::exit(0);
                            });
                            return;
                        }
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
        this
    }

    /// Re-reads live state. Returns `true` when anything displayed changed.
    fn refresh(&mut self) -> bool {
        let mut changed = false;
        if let Some(child) = self.startup.as_mut() {
            match child.try_wait() {
                Ok(None) => {}
                result => {
                    self.startup = None;
                    if !matches!(result, Ok(Some(status)) if status.success()) {
                        self.error = Some("Kiểm tra LANStream và các cổng PCM".into());
                    }
                    changed = true;
                }
            }
        }
        let cards = health::read_cards();
        if cards != self.health {
            self.health = cards;
            changed = true;
        }
        for (i, slot) in SLOTS.into_iter().enumerate() {
            let running = profile_window_running(slot);
            if self.running[i] != running {
                self.running[i] = running;
                changed = true;
            }
        }
        let engine = engine_label(&self.project_root);
        if self.engine != engine {
            self.engine = engine;
            changed = true;
        }
        changed
    }

    fn open(&mut self, slot: u8, cx: &mut Context<Self>) {
        if crate::win_preview::focus_existing_window_titled(&profile_window_title(slot)) {
            self.running[(slot - 1) as usize] = true;
            self.error = None;
            cx.notify();
            return;
        }
        let spawn = std::env::current_exe().and_then(|exe| {
            let mut cmd = Command::new(exe);
            cmd.arg(format!("--profile={slot}"));
            if self.project_root.join("bridge").is_dir() {
                cmd.env("TTL_PROJECT_ROOT", &self.project_root);
            }
            cmd.spawn().map(|_| ())
        });
        match spawn {
            Ok(()) => {
                // The studio window appears asynchronously; the ticker confirms it.
                self.error = None;
            }
            Err(err) => {
                self.error = Some(format!("Không mở được P{slot}"));
                eprintln!("control-center: launch P{slot} failed: {err}");
            }
        }
        cx.notify();
    }

    fn open_missing(&mut self, cx: &mut Context<Self>) {
        if self.startup.is_some() {
            return;
        }
        #[cfg(windows)]
        if let Ok(exe) = std::env::current_exe()
            && std::env::var_os("LOCALAPPDATA").is_some_and(|base| {
                PathBuf::from(base)
                    .join("Programs/LANStream/LANStream.exe")
                    .is_file()
            })
        {
            use std::os::windows::process::CommandExt;
            let shell = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default())
                .join("System32/WindowsPowerShell/v1.0/powershell.exe");
            match Command::new(shell)
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    include_str!("../../../../scripts/start_live_profiles.ps1"),
                ])
                .env("TP_CONTROL_CENTER", &exe)
                .creation_flags(0x08000000)
                .spawn()
            {
                Ok(child) => {
                    self.startup = Some(child);
                    self.error = None;
                }
                Err(_) => self.error = Some("Không mở được bộ ba phiên".into()),
            }
            cx.notify();
            return;
        }
        for (i, slot) in SLOTS.into_iter().enumerate() {
            if !self.running[i] {
                self.open(slot, cx);
            }
        }
    }

    fn on_update_click(&mut self, cx: &mut Context<Self>) {
        let state = self.updates.state().clone();
        match state {
            UpdateState::Available(info) => self.updates.start_install(info, None),
            UpdateState::Failed {
                info: Some(info), ..
            } => self.updates.start_install(info, None),
            UpdateState::Idle
            | UpdateState::UpToDate(_)
            | UpdateState::Offline(_)
            | UpdateState::Failed { info: None, .. } => self.updates.start_check(None),
            // Checking/downloading/verifying/installing: no action until done.
            _ => {}
        }
        cx.notify();
    }

    fn render_update_control(&self, cx: &mut Context<Self>) -> impl IntoElement {
        enum Kind {
            Primary,
            Secondary,
            Ghost,
            Warning,
        }
        let state = self.updates.state().clone();
        let (label, kind, enabled, tooltip): (String, Kind, bool, Option<String>) = match state {
            UpdateState::Idle => ("Kiểm tra cập nhật".to_owned(), Kind::Ghost, true, None),
            UpdateState::Checking => ("Đang kiểm tra...".to_owned(), Kind::Ghost, false, None),
            UpdateState::UpToDate(version) => (
                "Kiểm tra cập nhật".to_owned(),
                Kind::Ghost,
                true,
                Some(format!("Bạn đang dùng bản mới nhất (v{version})")),
            ),
            UpdateState::Offline(reason) => (
                "Kiểm tra cập nhật".to_owned(),
                Kind::Ghost,
                true,
                Some(format!(
                    "Không kiểm tra được bản mới: {}",
                    short_error(&reason)
                )),
            ),
            UpdateState::Available(info) => (
                format!("Cập nhật lên v{}", info.version),
                Kind::Primary,
                true,
                Some(
                    info.notes
                        .clone()
                        .unwrap_or_else(|| "Tải, xác minh SHA-256 và tự khởi động lại".to_owned()),
                ),
            ),
            UpdateState::Downloading {
                downloaded, total, ..
            } => (
                download_label(downloaded, total),
                Kind::Secondary,
                false,
                Some("Đang tải bản cập nhật tiktokTP".to_owned()),
            ),
            UpdateState::Verifying { .. } => (
                "Đang xác minh...".to_owned(),
                Kind::Secondary,
                false,
                Some("Đang kiểm tra kích thước và SHA-256".to_owned()),
            ),
            UpdateState::Installing { .. } => (
                "Đang cài đặt...".to_owned(),
                Kind::Secondary,
                false,
                Some("Đang cài đặt và khởi động lại".to_owned()),
            ),
            UpdateState::Installed { .. } => (
                "Đang khởi động lại...".to_owned(),
                Kind::Secondary,
                false,
                None,
            ),
            UpdateState::Failed {
                info: Some(_),
                message,
            } => (
                "Thử lại cập nhật".to_owned(),
                Kind::Warning,
                true,
                Some(message),
            ),
            UpdateState::Failed {
                info: None,
                message,
            } => (
                "Thử lại kiểm tra".to_owned(),
                Kind::Ghost,
                true,
                Some(message),
            ),
        };
        let mut button = Button::new("update-action").small().label(label);
        button = match kind {
            Kind::Primary => button.primary(),
            Kind::Secondary => button.secondary(),
            Kind::Ghost => button.ghost(),
            Kind::Warning => button.warning(),
        };
        if !enabled {
            button = button.disabled(true);
        }
        if let Some(tip) = tooltip {
            button = button.tooltip(tip);
        }
        button.on_click(cx.listener(|this, _, _, cx| this.on_update_click(cx)))
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let engine = self.engine.clone();
        let logo = Arc::new(Image::from_bytes(
            ImageFormat::Png,
            crate::branding::BRAND_PNG.to_vec(),
        ));
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                h_flex()
                    .items_center()
                    .gap(px(14.))
                    .child(
                        img(logo)
                            .w(px(56.))
                            .h(px(56.))
                            .rounded(px(14.))
                            .object_fit(ObjectFit::Contain),
                    )
                    .child(
                        v_flex()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(30.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(TEXT))
                                    .child("tiktokTP"),
                            )
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .text_color(rgb(MUTED))
                                    .child("Trung tâm điều khiển"),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.))
                            .px(px(14.))
                            .py(px(8.))
                            .rounded_full()
                            .bg(rgb(if engine.is_some() { OK_SOFT } else { WARN_SOFT }))
                            .child(
                                div()
                                    .w(px(8.))
                                    .h(px(8.))
                                    .rounded_full()
                                    .bg(rgb(if engine.is_some() { OK } else { WARN })),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .text_color(rgb(if engine.is_some() { OK } else { WARN }))
                                    .child(match &engine {
                                        Some(v) => format!("Engine {v}"),
                                        None => "Chưa có engine".to_string(),
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(14.))
                            .text_color(rgb(MUTED))
                            .child(concat!("v", env!("CARGO_PKG_VERSION"))),
                    )
                    .child(self.render_update_control(cx)),
            )
    }

    fn render_card(&self, slot: u8, running: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let card = &self.health[usize::from(slot - 1)];
        let status_text = if running { card.status } else { "Chưa mở" };
        let status_fg = if !running {
            MUTED
        } else if card.warning {
            WARN
        } else {
            OK
        };
        let status_bg = if running { OK_SOFT } else { 0x1a2130 };
        let open_button = if running {
            Button::new(("profile-focus", slot as usize))
                .secondary()
                .large()
                .label("Hiện cửa sổ")
        } else {
            Button::new(("profile-open", slot as usize))
                .primary()
                .large()
                .label("Mở phiên")
        };
        v_flex()
            .id(("profile-card", slot as usize))
            .flex_1()
            .min_h(px(320.))
            .justify_between()
            .gap(px(24.))
            .p(px(24.))
            .rounded(px(20.))
            .bg(rgb(if running { CARD_BG_LIVE } else { CARD_BG }))
            .border_1()
            .border_color(rgb(if running { BORDER_LIVE } else { BORDER }))
            .child(
                v_flex()
                    .gap(px(18.))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .w(px(60.))
                                    .h(px(60.))
                                    .rounded(px(16.))
                                    .bg(rgb(ACCENT_SOFT))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(26.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(ACCENT))
                                    .child(format!("P{slot}")),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .px(px(12.))
                                    .py(px(7.))
                                    .rounded_full()
                                    .bg(rgb(status_bg))
                                    .child(
                                        div().w(px(8.)).h(px(8.)).rounded_full().bg(rgb(status_fg)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(14.))
                                            .text_color(rgb(status_fg))
                                            .child(status_text),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(26.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT))
                                    .child(format!("Hồ sơ {slot}")),
                            )
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .text_color(rgb(MUTED))
                                    .child(card.output.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .text_color(rgb(MUTED))
                                    .child(card.source.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .text_color(rgb(MUTED))
                                    .child(card.link.clone()),
                            ),
                    ),
            )
            .child(open_button.on_click(cx.listener(move |this, _, _, cx| this.open(slot, cx))))
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let starting = self.startup.is_some();
        let update_failed = matches!(self.updates.state(), UpdateState::Failed { .. });
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(14.))
                    .text_color(rgb(if self.error.is_some() || update_failed {
                        DANGER
                    } else {
                        MUTED
                    }))
                    .child(match &self.error {
                        Some(err) => err.clone(),
                        None if update_failed => "Không cập nhật được — bấm Thử lại".to_string(),
                        None => "Kiểm tra hình và tiếng trước khi bấm LIVE".to_string(),
                    }),
            )
            .child(
                Button::new("open-all")
                    .secondary()
                    .large()
                    .disabled(starting)
                    .label(if starting {
                        "Đang kết nối…"
                    } else {
                        "Mở 3 phiên + LAN"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !starting {
                            this.open_missing(cx);
                        }
                    })),
            )
    }
}

impl Render for ControlCenter {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut cards = Vec::with_capacity(SLOTS.len());
        for (i, slot) in SLOTS.into_iter().enumerate() {
            cards.push(
                self.render_card(slot, self.running[i], cx)
                    .into_any_element(),
            );
        }
        v_flex()
            .size_full()
            .bg(rgb(PAGE_BG))
            .font_family("Segoe UI")
            .text_color(rgb(TEXT))
            .px(px(32.))
            .py(px(28.))
            .gap(px(24.))
            .child(self.render_header(cx))
            .child(
                h_flex()
                    .w_full()
                    .flex_1()
                    .items_stretch()
                    .gap(px(18.))
                    .children(cards),
            )
            .child(self.render_footer(cx))
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports: the GPUI Kit glob brings its own `test` attribute macro.
    use super::{profile_window_title, wants_control_center};

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn explicit_control_flag_always_opens_center() {
        assert!(wants_control_center(&args(&["--control"])));
        assert!(wants_control_center(&args(&["--control", "--profile=2"])));
    }

    #[test]
    fn profile_and_studio_flags_keep_the_egui_path() {
        assert!(!wants_control_center(&args(&["--profile=1"])));
        assert!(!wants_control_center(&args(&["--profile", "2"])));
        assert!(!wants_control_center(&args(&["--studio"])));
        assert!(!wants_control_center(&args(&["--egui"])));
    }

    #[test]
    fn profile_window_title_matches_studio_naming() {
        assert_eq!(profile_window_title(1), "tiktokTP [P1]");
        assert_eq!(profile_window_title(3), "tiktokTP [P3]");
    }
}
