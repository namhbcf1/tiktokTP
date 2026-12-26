//! Shared software-update controller + egui UI for tiktokTP.
//!
//! The GPUI control center and the egui studio both drive this controller:
//! network work happens on a detached worker thread and the UI only drains
//! channel events, so checking/downloading never blocks the frame loop.

use super::*;
use crate::updater::{self, ReleaseInfo, UpdateCheckOutcome};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

/// Callback used to wake the UI when an update event arrives.
pub(crate) type NotifyFn = Arc<dyn Fn() + Send + Sync + 'static>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpdateState {
    Idle,
    Checking,
    UpToDate(String),
    Offline(String),
    Available(ReleaseInfo),
    Downloading {
        info: ReleaseInfo,
        downloaded: u64,
        total: Option<u64>,
    },
    Verifying {
        info: ReleaseInfo,
    },
    Installing {
        info: ReleaseInfo,
    },
    Installed {
        version: String,
    },
    Failed {
        info: Option<ReleaseInfo>,
        message: String,
    },
}

impl UpdateState {
    /// True while the worker is actively downloading/installing.
    pub(crate) fn is_installing(&self) -> bool {
        matches!(
            self,
            UpdateState::Downloading { .. }
                | UpdateState::Verifying { .. }
                | UpdateState::Installing { .. }
                | UpdateState::Installed { .. }
        )
    }
}

#[derive(Debug)]
enum UpdateEvent {
    Checked(UpdateCheckOutcome),
    Downloading {
        downloaded: u64,
        total: Option<u64>,
    },
    Verifying,
    Installing,
    Installed,
    Failed {
        info: Option<ReleaseInfo>,
        message: String,
    },
}

/// Download progress as a whole percentage (0..=100) when the total size is known.
pub(crate) fn download_percent(downloaded: u64, total: Option<u64>) -> Option<u32> {
    let total = total.filter(|t| *t > 0)?;
    let pct = (u128::from(downloaded) * 100 / u128::from(total)).min(100);
    Some(pct as u32)
}

/// Compact Vietnamese status text shared by the GPUI header and the egui badge.
pub(crate) fn download_label(downloaded: u64, total: Option<u64>) -> String {
    match download_percent(downloaded, total) {
        Some(pct) => format!("Đang tải {pct}%"),
        None => format!("Đang tải {:.1} MB", downloaded as f64 / (1024.0 * 1024.0)),
    }
}

/// First line of an error, truncated for compact badge/footer display.
pub(crate) fn short_error(message: &str) -> String {
    let line = message.lines().next().unwrap_or(message).trim();
    let mut out: String = line.chars().take(72).collect();
    if line.chars().count() > 72 {
        out.push('…');
    }
    out
}

pub(crate) struct UpdateController {
    state: UpdateState,
    rx: Option<Receiver<UpdateEvent>>,
    info: Option<ReleaseInfo>,
    relaunch_args: Vec<String>,
    /// Egui modal visibility (the GPUI center has no modal).
    pub(crate) modal_open: bool,
    restart_requested: bool,
    restart_handled: bool,
}

impl UpdateController {
    pub(crate) fn new() -> Self {
        Self {
            state: UpdateState::Idle,
            rx: None,
            info: None,
            relaunch_args: std::env::args()
                .skip(1)
                .filter(|a| !a.starts_with("--apply-update"))
                .collect(),
            modal_open: false,
            restart_requested: false,
            restart_handled: false,
        }
    }

    pub(crate) fn state(&self) -> &UpdateState {
        &self.state
    }

    /// Starts a non-blocking check when no worker is active.
    pub(crate) fn start_check(&mut self, notify: Option<NotifyFn>) {
        if self.rx.is_some() || self.state.is_installing() || self.state == UpdateState::Checking {
            return;
        }
        self.info = None;
        self.state = UpdateState::Checking;
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        thread::spawn(move || {
            let outcome = updater::check_github_update();
            let _ = tx.send(UpdateEvent::Checked(outcome));
            if let Some(notify) = notify {
                notify();
            }
        });
    }

    /// Downloads, verifies and hands off to the detached self-replace helper.
    /// After [`UpdateController::take_restart_requested`] becomes true, the UI
    /// must close so the helper can replace the executable and relaunch it.
    pub(crate) fn start_install(&mut self, info: ReleaseInfo, notify: Option<NotifyFn>) {
        if self.rx.is_some() || self.state.is_installing() {
            return;
        }
        self.info = Some(info.clone());
        let total = info.size_bytes;
        self.state = UpdateState::Downloading {
            info: info.clone(),
            downloaded: 0,
            total,
        };
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let args = self.relaunch_args.clone();
        thread::spawn(move || {
            let notify_ref = &notify;
            let emit = |event: UpdateEvent| {
                let _ = tx.send(event);
                if let Some(notify) = notify_ref {
                    notify();
                }
            };

            let result = updater::download_pending_update(&info, &|downloaded, total| {
                emit(UpdateEvent::Downloading { downloaded, total });
            });
            let pending = match result {
                Ok(pending) => pending,
                Err(message) => {
                    updater::log_update(&format!(
                        "tải cập nhật v{} thất bại: {message}",
                        info.version
                    ));
                    emit(UpdateEvent::Failed {
                        info: Some(info.clone()),
                        message,
                    });
                    return;
                }
            };

            emit(UpdateEvent::Verifying);
            match updater::apply_pending_update(&pending, &info, &args) {
                Ok(()) => {
                    updater::log_update(&format!(
                        "đã tải và khởi chạy trình cập nhật v{}; ứng dụng sẽ đóng để thay thế tệp",
                        info.version
                    ));
                    emit(UpdateEvent::Installing);
                    emit(UpdateEvent::Installed);
                }
                Err(message) => {
                    updater::log_update(&format!(
                        "cài đặt cập nhật v{} thất bại: {message}",
                        info.version
                    ));
                    emit(UpdateEvent::Failed {
                        info: Some(info.clone()),
                        message,
                    });
                }
            }
        });
    }

    fn apply_event(&mut self, event: UpdateEvent) -> bool {
        match event {
            UpdateEvent::Checked(outcome) => {
                self.rx = None;
                self.state = match outcome {
                    UpdateCheckOutcome::UpToDate(version) => {
                        self.info = None;
                        UpdateState::UpToDate(version)
                    }
                    UpdateCheckOutcome::Offline(reason) => {
                        self.info = None;
                        UpdateState::Offline(reason)
                    }
                    UpdateCheckOutcome::Available(info) => {
                        self.info = Some(info.clone());
                        UpdateState::Available(info)
                    }
                };
                true
            }
            UpdateEvent::Downloading { downloaded, total } => {
                let Some(info) = self.info.clone() else {
                    return false;
                };
                self.state = UpdateState::Downloading {
                    info,
                    downloaded,
                    total: total.or_else(|| self.info.as_ref().and_then(|i| i.size_bytes)),
                };
                true
            }
            UpdateEvent::Verifying => {
                let Some(info) = self.info.clone() else {
                    return false;
                };
                self.state = UpdateState::Verifying { info };
                true
            }
            UpdateEvent::Installing => {
                let Some(info) = self.info.clone() else {
                    return false;
                };
                self.state = UpdateState::Installing { info };
                true
            }
            UpdateEvent::Installed => {
                self.rx = None;
                self.restart_requested = true;
                self.state = UpdateState::Installed {
                    version: self
                        .info
                        .as_ref()
                        .map(|i| i.version.clone())
                        .unwrap_or_default(),
                };
                true
            }
            UpdateEvent::Failed { info, message } => {
                self.rx = None;
                if info.is_some() {
                    self.info = info.clone();
                }
                self.state = UpdateState::Failed { info, message };
                true
            }
        }
    }

    /// Drains worker events. Returns `true` when the displayed state changed.
    pub(crate) fn poll(&mut self) -> bool {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = self.rx.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(event) => events.push(event),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        let mut changed = false;
        for event in events {
            changed |= self.apply_event(event);
        }
        if disconnected && self.rx.is_some() {
            // The worker died without sending a terminal event (e.g. panic).
            self.rx = None;
            self.state = UpdateState::Failed {
                info: self.info.clone(),
                message: "Tiến trình cập nhật dừng bất thường. Vui lòng thử lại.".to_owned(),
            };
            changed = true;
        }
        changed
    }

    /// One-shot flag telling the UI to close so the helper can replace the exe.
    pub(crate) fn take_restart_requested(&mut self) -> bool {
        if self.restart_requested && !self.restart_handled {
            self.restart_handled = true;
            true
        } else {
            false
        }
    }

    fn notifier(&self, ctx: &egui::Context) -> NotifyFn {
        let ctx = ctx.clone();
        Arc::new(move || ctx.request_repaint())
    }
}

impl StudioLiteApp {
    /// Drains update events and closes the studio window after a verified update
    /// has been handed to the helper, so on_exit can flush profiles and shut down
    /// outputs cleanly before the executable is replaced.
    pub(in crate::app) fn poll_software_update(&mut self, ctx: &egui::Context) {
        let changed = self.software_update.poll();
        if self.software_update.take_restart_requested() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            // Safety net: if the viewport does not close (e.g. a modal or the OS
            // blocks it), still let the helper proceed after a short grace period.
            thread::spawn(|| {
                thread::sleep(Duration::from_secs(8));
                std::process::exit(0);
            });
        }
        if changed {
            ctx.request_repaint();
        }
    }

    /// Opens the update dialog from the Help menu and starts a fresh check.
    pub(in crate::app) fn open_software_update_dialog(&mut self, ctx: &egui::Context) {
        self.software_update.modal_open = true;
        let notify = self.software_update.notifier(ctx);
        self.software_update.start_check(Some(notify));
    }

    /// Compact status-bar button. Hidden when idle/checking/up-to-date/offline
    /// so those states stay unobtrusive.
    pub(in crate::app) fn ui_software_update_badge(&mut self, ui: &mut egui::Ui) {
        let (label, fg, fill, stroke, tip) = match self.software_update.state() {
            UpdateState::Available(info) => (
                format!("Cập nhật lên v{}", info.version),
                Color32::WHITE,
                ACCENT_CRIMSON,
                Color32::from_rgb(251, 113, 133),
                "Tải, xác minh SHA-256 và khởi động lại để cập nhật tiktokTP".to_owned(),
            ),
            UpdateState::Downloading {
                downloaded, total, ..
            } => (
                download_label(*downloaded, *total),
                TEXT_PRIMARY,
                BG_SURFACE,
                BORDER_CONTROL,
                "Đang tải bản cập nhật tiktokTP".to_owned(),
            ),
            UpdateState::Verifying { .. } => (
                "Đang xác minh...".to_owned(),
                TEXT_PRIMARY,
                BG_SURFACE,
                BORDER_CONTROL,
                "Đang kiểm tra kích thước và SHA-256".to_owned(),
            ),
            UpdateState::Installing { .. } | UpdateState::Installed { .. } => (
                "Đang cập nhật...".to_owned(),
                TEXT_PRIMARY,
                BG_SURFACE,
                BORDER_CONTROL,
                "Đang cài đặt và khởi động lại".to_owned(),
            ),
            UpdateState::Failed {
                info: Some(_),
                message,
            } => (
                "Thử lại cập nhật".to_owned(),
                STATE_AMBER,
                Color32::from_rgb(36, 29, 16),
                Color32::from_rgb(66, 51, 24),
                short_error(message),
            ),
            _ => return,
        };
        let button = egui::Button::new(RichText::new(label).color(fg).strong().size(11.0))
            .fill(fill)
            .stroke(Stroke::new(1.0_f32, stroke))
            .corner_radius(CornerRadius::same(4))
            .min_size(Vec2::new(0.0, 22.0));
        if ui.add(button).on_hover_text(tip).clicked() {
            self.software_update.modal_open = true;
        }
    }

    pub(in crate::app) fn ui_modal_software_update(&mut self, ctx: &egui::Context) {
        if !self.software_update.modal_open {
            return;
        }
        let mut open = self.software_update.modal_open;
        let mut close_now = false;
        let notify = self.software_update.notifier(ctx);
        show_studio_modal(
            ctx,
            "software_update_modal",
            "Cập nhật tiktokTP",
            Some(ObsIcon::CloudDownload),
            450.0,
            &mut open,
            |ui, inner_w| {
                ui.label(
                    RichText::new(format!(
                        "Phiên bản hiện tại: v{}  ·  GitHub: {}",
                        updater::APP_VERSION,
                        updater::GITHUB_REPO
                    ))
                    .color(TEXT_SECONDARY)
                    .size(11.5),
                );
                ui.add_space(8.0);

                let state = self.software_update.state().clone();
                let mut trigger_check = false;
                let mut trigger_install: Option<ReleaseInfo> = None;

                match state {
                    UpdateState::Idle | UpdateState::Checking => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new("Đang kiểm tra bản mới...")
                                    .color(TEXT_PRIMARY)
                                    .size(12.5),
                            );
                        });
                    }
                    UpdateState::UpToDate(version) => {
                        ui.label(
                            RichText::new(format!("Bạn đang dùng bản mới nhất (v{version})."))
                                .color(Color32::from_rgb(52, 211, 153))
                                .size(12.5),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "tiktokTP tự kiểm tra bản mới khi khởi động và chỉ báo khi có bản cập nhật.",
                            )
                            .color(TEXT_SECONDARY)
                            .size(11.5),
                        );
                    }
                    UpdateState::Offline(reason) => {
                        ui.label(
                            RichText::new("Không kiểm tra được bản mới. Hãy kiểm tra kết nối mạng rồi thử lại.")
                                .color(STATE_AMBER)
                                .size(12.5),
                        );
                        ui.add_space(4.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(short_error(&reason))
                                    .color(TEXT_MUTED)
                                    .size(11.0),
                            )
                            .wrap(),
                        );
                        trigger_check = true;
                    }
                    UpdateState::Available(info) => {
                        let can_install = self.software_update_can_install();
                        egui::Frame::new()
                            .fill(BG_SURFACE)
                            .stroke(Stroke::new(1.0_f32, BORDER_DOCK))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_width((inner_w - 20.0).max(120.0));
                                ui.label(
                                    RichText::new(format!("Bản mới v{} đã sẵn sàng", info.version))
                                        .color(TEXT_PRIMARY)
                                        .strong()
                                        .size(13.0),
                                );
                                if let Some(notes) = &info.notes {
                                    ui.add_space(4.0);
                                    egui::ScrollArea::vertical()
                                        .max_height(140.0)
                                        .show(ui, |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(notes)
                                                        .color(TEXT_SECONDARY)
                                                        .size(11.5),
                                                )
                                                .wrap(),
                                            );
                                        });
                                }
                                let size_text = info
                                    .size_bytes
                                    .map(|s| format!("{:.1} MB", s as f64 / (1024.0 * 1024.0)))
                                    .unwrap_or_else(|| "không rõ dung lượng".to_owned());
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(format!(
                                        "Tải {size_text}, xác minh SHA-256 rồi tự khởi động lại. Dữ liệu .runtime, .userdata và bridge được giữ nguyên."
                                    ))
                                    .color(TEXT_MUTED)
                                    .size(11.0),
                                );
                            });
                        ui.add_space(8.0);
                        if !can_install {
                            ui.label(
                                RichText::new(
                                    "Hãy dừng LIVE, dừng ghi hình và đợi tác vụ hiện tại xong trước khi cập nhật.",
                                )
                                .color(STATE_AMBER)
                                .size(11.5),
                            );
                            ui.add_space(4.0);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if modal_primary_button(ui, "Cập nhật", can_install).clicked() {
                                trigger_install = Some(info.clone());
                            }
                            if modal_secondary_button(ui, "Để sau").clicked() {
                                close_now = true;
                            }
                        });
                    }
                    UpdateState::Downloading {
                        downloaded, total, ..
                    } => {
                        let frac = total
                            .filter(|t| *t > 0)
                            .map(|t| (downloaded as f64 / t as f64).clamp(0.0, 1.0))
                            .unwrap_or(0.0);
                        let text = download_label(downloaded, total);
                        ui.add(
                            egui::ProgressBar::new(frac as f32)
                                .desired_width(inner_w)
                                .animate(total.is_none())
                                .text(text),
                        );
                        ui.add_space(4.0);
                        if let Some(total) = total {
                            ui.label(
                                RichText::new(format!(
                                    "{:.1} / {:.1} MB",
                                    downloaded as f64 / (1024.0 * 1024.0),
                                    total as f64 / (1024.0 * 1024.0)
                                ))
                                .color(TEXT_MUTED)
                                .size(11.0),
                            );
                        }
                        ui.label(
                            RichText::new("Bạn có thể thu nhỏ cửa sổ; tiktokTP sẽ tự khởi động lại sau khi xác minh xong.")
                                .color(TEXT_SECONDARY)
                                .size(11.5),
                        );
                    }
                    UpdateState::Verifying { .. } => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new("Đang xác minh kích thước và SHA-256...")
                                    .color(TEXT_PRIMARY)
                                    .size(12.5),
                            );
                        });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Chỉ tệp khớp hoàn toàn với SHA-256 công bố mới được cài đặt.",
                            )
                            .color(TEXT_SECONDARY)
                            .size(11.5),
                        );
                    }
                    UpdateState::Installing { .. } | UpdateState::Installed { .. } => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new("Đang cài đặt và khởi động lại...")
                                    .color(TEXT_PRIMARY)
                                    .size(12.5),
                            );
                        });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Các phiên P1/P2/P3 đang chạy sẽ được giữ nguyên; tệp thực thi mới được áp dụng khi khởi động lại.")
                                .color(TEXT_SECONDARY)
                                .size(11.5),
                        );
                    }
                    UpdateState::Failed { info, message } => {
                        ui.label(
                            RichText::new("Cập nhật chưa hoàn tất")
                                .color(STATE_RED)
                                .strong()
                                .size(12.5),
                        );
                        ui.add_space(4.0);
                        egui::Frame::new()
                            .fill(Color32::from_rgb(38, 19, 24))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(72, 32, 40)))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ui.set_width((inner_w - 16.0).max(120.0));
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(message)
                                            .color(Color32::from_rgb(254, 202, 202))
                                            .size(11.5),
                                    )
                                    .wrap(),
                                );
                            });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Bản cập nhật đã tải dở sẽ được tải lại; dữ liệu của bạn không bị ảnh hưởng.")
                                .color(TEXT_MUTED)
                                .size(11.0),
                        );
                        if info.is_some() {
                            if !self.software_update_can_install() {
                                ui.label(
                                    RichText::new("Hãy dừng LIVE/ghi hình trước khi thử lại.")
                                        .color(STATE_AMBER)
                                        .size(11.5),
                                );
                            }
                            let can_install = self.software_update_can_install();
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if modal_primary_button(ui, "Thử lại", can_install).clicked()
                                    && let Some(info) = info.clone()
                                {
                                    trigger_install = Some(info);
                                }
                                if modal_secondary_button(ui, "Đóng").clicked() {
                                    close_now = true;
                                }
                            });
                        } else {
                            trigger_check = true;
                        }
                    }
                }

                if trigger_check
                    && matches!(
                        self.software_update.state(),
                        UpdateState::Offline(_) | UpdateState::Failed { info: None, .. }
                    )
                {
                    ui.add_space(8.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if modal_primary_button(ui, "Thử lại", true).clicked() {
                            let notify = notify.clone();
                            self.software_update.start_check(Some(notify));
                        }
                        if modal_secondary_button(ui, "Đóng").clicked() {
                            close_now = true;
                        }
                    });
                }
                if let Some(info) = trigger_install {
                    self.software_update
                        .start_install(info, Some(notify.clone()));
                }
            },
        );
        if close_now {
            open = false;
        }
        self.software_update.modal_open = open;
    }

    /// Updates are refused while a LIVE/recording is active or a modal operation
    /// is still in flight, so the automatic relaunch never interrupts a broadcast.
    fn software_update_can_install(&self) -> bool {
        !self.is_live
            && !self.is_recording
            && self.busy_label.is_none()
            && self.pending_confirm.is_none()
            && !self.engine_download_inflight
            && !self.engine_check_inflight
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_percent_rounds_down_and_handles_unknown_total() {
        assert_eq!(download_percent(0, None), None);
        assert_eq!(download_percent(0, Some(0)), None);
        assert_eq!(download_percent(42, Some(100)), Some(42));
        assert_eq!(download_percent(1, Some(3)), Some(33));
        assert_eq!(download_percent(100, Some(100)), Some(100));
        assert_eq!(download_percent(150, Some(100)), Some(100));
    }

    #[test]
    fn download_label_shows_percent_or_megabytes() {
        assert_eq!(download_label(42, Some(100)), "Đang tải 42%");
        assert_eq!(download_label(1024 * 1024, None), "Đang tải 1.0 MB");
    }

    #[test]
    fn failed_state_with_info_is_retryable_and_installing_states_are_busy() {
        let info = ReleaseInfo {
            version: "1.8.0".to_owned(),
            tag: "v1.8.0".to_owned(),
            download_url:
                "https://github.com/namhbcf1/tiktokTP/releases/download/v1.8.0/tiktokTP.exe"
                    .to_owned(),
            sha256: Some("a".repeat(64)),
            size_bytes: Some(28_600_000),
            notes: None,
        };
        let downloading = UpdateState::Downloading {
            info: info.clone(),
            downloaded: 1,
            total: Some(100),
        };
        assert!(downloading.is_installing());
        assert!(!UpdateState::Available(info.clone()).is_installing());
        assert!(
            !UpdateState::Failed {
                info: Some(info),
                message: "lỗi".to_owned()
            }
            .is_installing()
        );
        assert_eq!(short_error("dòng một\ndòng hai"), "dòng một");
    }

    #[test]
    fn controller_transitions_on_worker_events_without_blocking() {
        let mut controller = UpdateController::new();
        assert_eq!(controller.state(), &UpdateState::Idle);
        assert!(!controller.poll());

        let info = ReleaseInfo {
            version: "1.8.0".to_owned(),
            tag: "v1.8.0".to_owned(),
            download_url:
                "https://github.com/namhbcf1/tiktokTP/releases/download/v1.8.0/tiktokTP.exe"
                    .to_owned(),
            sha256: Some("a".repeat(64)),
            size_bytes: Some(28_600_000),
            notes: None,
        };
        controller.info = Some(info.clone());
        assert!(
            controller.apply_event(UpdateEvent::Checked(UpdateCheckOutcome::Available(
                info.clone()
            )))
        );
        assert_eq!(controller.state(), &UpdateState::Available(info.clone()));

        assert!(controller.apply_event(UpdateEvent::Downloading {
            downloaded: 42,
            total: Some(100),
        }));
        match controller.state() {
            UpdateState::Downloading {
                downloaded,
                total,
                info: state_info,
            } => {
                assert_eq!((*downloaded, *total), (42, Some(100)));
                assert_eq!(state_info.version, "1.8.0");
            }
            other => panic!("unexpected state: {other:?}"),
        }

        assert!(controller.apply_event(UpdateEvent::Verifying));
        assert!(matches!(controller.state(), UpdateState::Verifying { .. }));
        assert!(controller.apply_event(UpdateEvent::Installing));
        assert!(matches!(controller.state(), UpdateState::Installing { .. }));
        assert!(!controller.take_restart_requested());
        assert!(controller.apply_event(UpdateEvent::Installed));
        assert!(controller.state().is_installing());
        assert!(controller.take_restart_requested());
        assert!(!controller.take_restart_requested());
    }

    #[test]
    fn offline_and_failure_events_clear_the_worker() {
        let mut controller = UpdateController::new();
        controller.rx = Some(mpsc::channel().1);
        assert!(
            controller.apply_event(UpdateEvent::Checked(UpdateCheckOutcome::Offline(
                "mất mạng".to_owned()
            )))
        );
        assert_eq!(
            controller.state(),
            &UpdateState::Offline("mất mạng".to_owned())
        );
        assert!(controller.rx.is_none());

        controller.rx = Some(mpsc::channel().1);
        assert!(controller.apply_event(UpdateEvent::Failed {
            info: None,
            message: "lỗi mạng".to_owned(),
        }));
        assert!(matches!(
            controller.state(),
            UpdateState::Failed { info: None, .. }
        ));
        assert!(controller.rx.is_none());
    }
}
