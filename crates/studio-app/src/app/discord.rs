//! Settings → Discord tab: official Discord bot voice (audio only).
//!
//! The controller owns the voice worker thread; this module holds UI state,
//! runs the background voice-room discovery (REST) and persists the bot config
//! next to the profile's other private data (`.userdata\discord_voice.json`,
//! per profile via userdata_dir).
//!
//! Setup is deliberately token-only: paste the bot token once, then the app can
//! find the servers/voice channels the bot may join and pick the room itself.
//! Discord does not offer a QR login that mints bot tokens, so no QR/self-bot
//! path is used here.

use super::*;
use studio_discord::{
    DEVELOPER_PORTAL_URL, DiscordConfig, DiscordController, DiscoveryOutcome, VoiceChannel,
    VoiceState, discover_voice_channels_blocking, empty_channels_message, invite_url_for_client_id,
    invite_url_from_token, pick_voice_channel,
};

type DiscoveryResult = Result<DiscoveryOutcome, String>;

pub(in crate::app) struct DiscordUi {
    pub config: DiscordConfig,
    pub controller: DiscordController,
    loaded: bool,
    show_token: bool,
    /// (message, is_error)
    notice: Option<(String, bool)>,
    discovering: bool,
    discovery_rx: Option<std::sync::mpsc::Receiver<DiscoveryResult>>,
    targets: Vec<VoiceChannel>,
    bot_id: Option<u64>,
    auto_join_attempted: bool,
}

impl DiscordUi {
    pub(in crate::app) fn new() -> Self {
        Self {
            config: DiscordConfig::default(),
            controller: DiscordController::new(),
            loaded: false,
            show_token: false,
            notice: None,
            discovering: false,
            discovery_rx: None,
            targets: Vec::new(),
            bot_id: None,
            auto_join_attempted: true,
        }
    }
}

fn current_discord_slot() -> u8 {
    let raw = studio_core::bridge_client::active_profile_slot();
    if (1..=3).contains(&raw) { raw } else { 1 }
}

impl StudioLiteApp {
    fn discord_config_path(&self) -> PathBuf {
        super::state::userdata_dir(&self.project_root).join("discord_voice.json")
    }

    fn ensure_discord_loaded(&mut self) {
        if self.discord.loaded {
            return;
        }
        self.discord.config = DiscordConfig::load(&self.discord_config_path());
        self.discord.loaded = true;
        // Auto-join only once per app launch, and only when it was already
        // enabled in the saved config (ticking the box mid-session must not
        // unexpectedly start streaming).
        self.discord.auto_join_attempted = !self.discord.config.auto_join;
    }

    fn save_discord_config(&mut self) -> bool {
        let path = self.discord_config_path();
        match self.discord.config.save(&path) {
            Ok(()) => true,
            Err(e) => {
                self.discord.notice = Some((format!("Không lưu được cấu hình Discord: {e}"), true));
                false
            }
        }
    }

    fn normalize_discord_fields(&mut self) {
        self.discord.config.token = self.discord.config.normalized_token();
        self.discord.config.guild_id = self.discord.config.guild_id.trim().to_string();
        self.discord.config.channel_id = self.discord.config.channel_id.trim().to_string();
    }

    fn start_discord_discovery(&mut self) {
        if self.discord.discovering {
            return;
        }
        let token = self.discord.config.normalized_token();
        if token.is_empty() {
            self.discord.notice =
                Some(("Dán Bot Token trước khi tìm kênh voice.".to_string(), true));
            return;
        }
        if token.len() < 20 || token.contains(char::is_whitespace) {
            self.discord.notice = Some(("Bot Token trông không hợp lệ.".to_string(), true));
            return;
        }
        self.discord.config.token = token.clone();
        let _ = self.save_discord_config();
        self.discord.targets.clear();
        let (tx, rx) = std::sync::mpsc::channel();
        self.discord.discovery_rx = Some(rx);
        let spawn = std::thread::Builder::new()
            .name("tp-discord-discover".to_string())
            .spawn(move || {
                let _ = tx.send(discover_voice_channels_blocking(&token));
            });
        match spawn {
            Ok(_) => {
                self.discord.discovering = true;
                self.discord.notice = Some((
                    "Đang tìm server & kênh voice bot có thể vào...".to_string(),
                    false,
                ));
            }
            Err(e) => {
                self.discord.discovery_rx = None;
                self.discord.discovering = false;
                self.discord.notice = Some((format!("Không tạo được luồng tìm kênh: {e}"), true));
            }
        }
    }

    fn poll_discord_discovery(&mut self) {
        let received = match self.discord.discovery_rx.as_ref() {
            Some(rx) => match rx.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Luồng tìm kênh đã dừng bất thường.".to_string()))
                }
            },
            None => None,
        };
        let Some(result) = received else {
            return;
        };
        self.discord.discovery_rx = None;
        self.discord.discovering = false;
        match result {
            Ok(outcome) => {
                self.discord.bot_id = Some(outcome.bot_id);
                if outcome.channels.is_empty() {
                    self.discord.targets.clear();
                    self.discord.notice = Some((empty_channels_message(&outcome), true));
                    return;
                }
                let chosen = pick_voice_channel(
                    &outcome.channels,
                    Some(self.discord.config.channel_id.as_str()),
                )
                .cloned();
                let count = outcome.channels.len();
                let guild_count = outcome.guild_count;
                let bot_name = outcome.bot_name.clone();
                self.discord.targets = outcome.channels;
                if let Some(chosen) = chosen {
                    let next_guild = chosen.guild_id.to_string();
                    let next_channel = chosen.channel_id.to_string();
                    let changed = self.discord.config.guild_id != next_guild
                        || self.discord.config.channel_id != next_channel;
                    self.discord.config.guild_id = next_guild;
                    self.discord.config.channel_id = next_channel;
                    if changed {
                        let _ = self.save_discord_config();
                    }
                    self.discord.notice = Some((
                        format!(
                            "Bot @{bot_name} ở {guild_count} server — tìm thấy {count} kênh voice. Đã chọn: {}.",
                            chosen.label()
                        ),
                        false,
                    ));
                }
            }
            Err(e) => {
                self.discord.targets.clear();
                self.discord.notice = Some((e, true));
            }
        }
    }

    /// Called once per egui frame (not only while the Settings modal is open)
    /// so auto-join, discovery results and the worker status keep updating.
    pub(in crate::app) fn poll_discord(&mut self, ctx: &egui::Context) {
        self.ensure_discord_loaded();
        self.discord.controller.poll();
        self.poll_discord_discovery();

        let token = self.discord.config.normalized_token();
        if !self.discord.auto_join_attempted
            && self.discord.config.auto_join
            && token.len() >= 20
            && !token.contains(char::is_whitespace)
            && !self.discord.controller.is_active()
        {
            self.discord.auto_join_attempted = true;
            let slot = current_discord_slot();
            match self
                .discord
                .controller
                .start(self.discord.config.clone(), slot)
            {
                Ok(()) => {
                    self.discord.notice =
                        Some(("Tự động vào kênh voice Discord...".to_string(), false));
                }
                Err(e) => self.discord.notice = Some((e, true)),
            }
        }

        if self.discord.discovering || self.discord.controller.is_active() {
            ctx.request_repaint_after(Duration::from_millis(400));
        }
    }

    pub(in crate::app) fn ui_discord_settings(&mut self, ui: &mut egui::Ui) {
        self.ensure_discord_loaded();
        self.discord.controller.poll();
        self.poll_discord_discovery();

        let slot = current_discord_slot();
        let port = self.discord.config.port_for_slot(slot);
        let active = self.discord.controller.is_active();
        let token = self.discord.config.normalized_token();
        let invite_url = invite_url_from_token(&token)
            .or_else(|| self.discord.bot_id.map(invite_url_for_client_id));
        let can_invite = invite_url.is_some() && !token.is_empty();

        ui.label(
            RichText::new("Discord voice (chỉ tiếng)")
                .color(TEXT_PRIMARY)
                .size(14.0)
                .strong(),
        );
        ui.add_space(3.0);
        ui.add(
            egui::Label::new(
                RichText::new(
                    "Dán Bot Token một lần — app tự tìm server & kênh voice phù hợp rồi vào kênh. Bot phát đúng tiếng của phiên này (mic đã xử lý + LANStream); không có hình, không phải Go Live.",
                )
                .color(TEXT_SECONDARY)
                .size(12.0),
            )
            .wrap(),
        );
        ui.add_space(6.0);

        // ── Step 1: token (the only manual secret) ───────────────────────────
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Bước 1 · Tạo bot & copy token:")
                    .color(TEXT_SECONDARY)
                    .size(11.5),
            );
            if ui
                .button(RichText::new("Mở trang tạo bot ↗").size(11.5))
                .on_hover_text("discord.com/developers/applications — New Application → Bot → Reset Token → Copy")
                .clicked()
            {
                ui.ctx()
                    .open_url(egui::OpenUrl::new_tab(DEVELOPER_PORTAL_URL));
            }
        });
        ui.add(
            egui::Label::new(
                RichText::new(
                    "New Application → đặt tên → mục Bot → Reset Token → Copy. Chỉ làm một lần cho mỗi bot.",
                )
                .color(TEXT_MUTED)
                .size(11.0),
            )
            .wrap(),
        );
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            ui.label(RichText::new("Bot Token").color(TEXT_SECONDARY).size(11.5));
            ui.checkbox(
                &mut self.discord.show_token,
                RichText::new("Hiện token").size(11.0),
            );
        });
        ui.add(
            egui::TextEdit::singleline(&mut self.discord.config.token)
                .password(!self.discord.show_token)
                .hint_text("Dán token của bot vào đây...")
                .desired_width(f32::INFINITY)
                .font(egui::FontId::monospace(12.0)),
        );
        ui.add_space(4.0);

        // ── Action row 1: save / invite / discover ───────────────────────────
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !active,
                    egui::Button::new(RichText::new("Lưu token").size(12.0)),
                )
                .clicked()
            {
                self.normalize_discord_fields();
                if self.save_discord_config() {
                    self.discord.notice = Some(("Đã lưu token cho phiên này.".to_string(), false));
                }
            }
            let invite_btn = ui.add_enabled(
                !active && can_invite,
                egui::Button::new(RichText::new("Mời bot vào server ↗").size(12.0)),
            );
            let invite_clicked = invite_btn.on_disabled_hover_text(
                "Dán token hợp lệ trước, rồi bấm để mở trang mời bot (chọn server → Authorize).",
            ).clicked();
            if invite_clicked && let Some(url) = invite_url {
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                self.discord.notice = Some((
                    "Đã mở trang mời bot — chọn server của bạn rồi bấm Authorize, sau đó quay lại đây bấm 'Tìm kênh voice' hoặc 'Vào kênh voice'.".to_string(),
                    false,
                ));
            }
            let discover_label = if self.discord.discovering {
                "Đang tìm kênh..."
            } else {
                "Tìm kênh voice"
            };
            if ui
                .add_enabled(
                    !active && !self.discord.discovering,
                    egui::Button::new(RichText::new(discover_label).size(12.0)),
                )
                .on_hover_text("Tìm các kênh voice bot có quyền Xem + Kết nối + Nói và tự chọn kênh phù hợp")
                .clicked()
            {
                self.start_discord_discovery();
            }
        });
        ui.add_space(3.0);

        // ── Discovered rooms ─────────────────────────────────────────────────
        if !self.discord.targets.is_empty() {
            let current_label = self
                .discord
                .targets
                .iter()
                .find(|c| c.channel_id.to_string() == self.discord.config.channel_id.trim())
                .map(VoiceChannel::label)
                .unwrap_or_else(|| "Chọn kênh voice...".to_string());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Kênh voice tìm được")
                        .color(TEXT_SECONDARY)
                        .size(11.5),
                );
                let targets = self.discord.targets.clone();
                egui::ComboBox::from_id_salt("discord_voice_target")
                    .selected_text(current_label)
                    .width(300.0)
                    .show_ui(ui, |ui| {
                        for target in &targets {
                            let id = target.channel_id.to_string();
                            let selected = self.discord.config.channel_id == id
                                && self.discord.config.guild_id == target.guild_id.to_string();
                            if ui.selectable_label(selected, target.label()).clicked() && !selected
                            {
                                self.discord.config.guild_id = target.guild_id.to_string();
                                self.discord.config.channel_id = id;
                                let _ = self.save_discord_config();
                                self.discord.notice =
                                    Some((format!("Đã chọn kênh {}.", target.label()), false));
                            }
                        }
                    });
            });
        }

        let saved_target = self
            .discord
            .targets
            .iter()
            .find(|c| c.channel_id.to_string() == self.discord.config.channel_id.trim())
            .map(VoiceChannel::label);
        let room_summary = match saved_target {
            Some(label) => format!("Kênh sẽ vào: {label}"),
            None if self.discord.config.guild_id.trim().is_empty()
                && self.discord.config.channel_id.trim().is_empty() =>
            {
                "Kênh sẽ vào: tự tìm khi bấm 'Vào kênh voice' (hoặc bấm 'Tìm kênh voice' để xem danh sách)."
                    .to_string()
            }
            None => format!(
                "Kênh sẽ vào: server {} · kênh {} (ID thủ công)",
                self.discord.config.guild_id.trim(),
                self.discord.config.channel_id.trim()
            ),
        };
        ui.add(
            egui::Label::new(RichText::new(room_summary).color(TEXT_SECONDARY).size(11.5)).wrap(),
        );

        let auto_join_resp = ui.add_enabled(
            !active,
            egui::Checkbox::new(
                &mut self.discord.config.auto_join,
                RichText::new("Tự động vào kênh khi mở phiên này").size(11.5),
            ),
        );
        if auto_join_resp.changed() && self.save_discord_config() && self.discord.config.auto_join {
            self.discord.notice = Some((
                "Đã bật tự động vào kênh — có hiệu lực từ lần mở phiên tiếp theo (hoặc bấm 'Vào kênh voice' ngay bây giờ)."
                    .to_string(),
                false,
            ));
        }
        ui.add_space(4.0);

        // ── Action row 2: join / leave ───────────────────────────────────────
        ui.horizontal(|ui| {
            let join_label = if self.discord.config.guild_id.trim().is_empty()
                && self.discord.config.channel_id.trim().is_empty()
            {
                "Vào kênh voice (tự tìm)"
            } else {
                "Vào kênh voice"
            };
            if ui
                .add_enabled(
                    !active,
                    egui::Button::new(RichText::new(join_label).size(12.0)),
                )
                .clicked()
            {
                self.normalize_discord_fields();
                if self.save_discord_config() {
                    match self
                        .discord
                        .controller
                        .start(self.discord.config.clone(), slot)
                    {
                        Ok(()) => {
                            self.discord.notice =
                                Some(("Đang kết nối Discord voice...".to_string(), false));
                        }
                        Err(e) => self.discord.notice = Some((e, true)),
                    }
                }
            }
            if ui
                .add_enabled(
                    active,
                    egui::Button::new(RichText::new("Rời kênh").size(12.0)),
                )
                .clicked()
            {
                self.discord.controller.stop();
                self.discord.notice = Some(("Đang rời kênh voice...".to_string(), false));
            }
        });

        ui.add_space(4.0);
        let status = self.discord.controller.status();
        let (state_col, state_label) = match status.state {
            VoiceState::Stopped => (TEXT_SECONDARY, "Đã dừng"),
            VoiceState::Connecting => (STATE_AMBER, "Đang kết nối"),
            VoiceState::Connected => (STATE_EMERALD, "Đang phát"),
            VoiceState::Error => (STATE_RED, "Lỗi"),
        };
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Trạng thái:")
                    .color(TEXT_SECONDARY)
                    .size(12.0),
            );
            ui.label(
                RichText::new(state_label)
                    .color(state_col)
                    .size(12.0)
                    .strong(),
            );
            if !status.bot_name.is_empty() {
                ui.label(
                    RichText::new(format!("· bot @{}", status.bot_name))
                        .color(TEXT_SECONDARY)
                        .size(12.0),
                );
            }
        });
        ui.add(
            egui::Label::new(
                RichText::new(&status.message)
                    .color(if status.state == VoiceState::Error {
                        STATE_RED
                    } else {
                        TEXT_SECONDARY
                    })
                    .size(12.0),
            )
            .wrap(),
        );
        if status.state == VoiceState::Connected && status.router_frames > 0 {
            ui.label(
                RichText::new(format!(
                    "Đã nhận {:.1} s tiếng từ router.",
                    status.router_frames as f64 / 48_000.0
                ))
                .color(TEXT_SECONDARY)
                .size(11.5),
            );
        }
        if let Some((msg, is_err)) = &self.discord.notice {
            ui.add_space(2.0);
            ui.add(
                egui::Label::new(
                    RichText::new(msg)
                        .color(if *is_err { STATE_RED } else { STATE_EMERALD })
                        .size(11.5),
                )
                .wrap(),
            );
        }
        ui.add_space(6.0);

        // ── Advanced manual IDs (kept for compatibility / explicit override) ─
        egui::CollapsingHeader::new(RichText::new("Nâng cao: tự nhập Server ID & kênh (không bắt buộc)").size(11.5))
            .default_open(false)
            .show(ui, |ui| {
                ui.label(RichText::new("Server (Guild) ID").color(TEXT_SECONDARY).size(11.0));
                ui.add(
                    egui::TextEdit::singleline(&mut self.discord.config.guild_id)
                        .hint_text("Để trống cả hai ô để app tự tìm")
                        .desired_width(f32::INFINITY)
                        .font(egui::FontId::monospace(12.0)),
                );
                ui.label(RichText::new("Voice Channel ID").color(TEXT_SECONDARY).size(11.0));
                ui.add(
                    egui::TextEdit::singleline(&mut self.discord.config.channel_id)
                        .hint_text("Để trống cả hai ô để app tự tìm")
                        .desired_width(f32::INFINITY)
                        .font(egui::FontId::monospace(12.0)),
                );
                ui.small(
                    "Chỉ cần nhập khi bạn muốn ép bot vào đúng một kênh. Nếu để trống cả hai, app tự dò server/kênh voice mà bot có quyền vào.",
                );
            });

        egui::CollapsingHeader::new(RichText::new("QR đăng nhập? Bảo mật token & hướng dẫn chi tiết").size(11.5))
            .default_open(false)
            .show(ui, |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Discord không có đăng nhập QR để lấy Bot Token. Token chỉ lấy từ Developer Portal (hoặc Reset Token tại đó); đăng nhập tài khoản bằng QR sẽ tạo user token (self-bot) — trái ToS Discord nên app không dùng. App cũng không tự tạo bot thay bạn.",
                        )
                        .color(TEXT_SECONDARY)
                        .size(11.0),
                    )
                    .wrap(),
                );
                ui.add_space(2.0);
                for line in [
                    "• Lần đầu: bấm 'Mở trang tạo bot' → New Application → mục Bot → Reset Token → Copy token dán vào ô Bot Token.",
                    "• Bấm 'Mời bot vào server' → chọn server → Authorize (cần quyền Manage Server). Nếu bot đã ở server rồi thì bỏ qua bước này.",
                    "• Bấm 'Tìm kênh voice' để xem danh sách kênh bot được phép vào, hoặc bấm thẳng 'Vào kênh voice' để app tự chọn kênh phù hợp.",
                    "• Bot chỉ vào được kênh voice của server, không gọi DM. Cần TP Audio Router đang chạy để có tiếng.",
                    "• Token lưu cục bộ trong .userdata\\discord_voice.json của phiên này — không chia sẻ thư mục .userdata hay token cho người khác.",
                ] {
                    ui.add(
                        egui::Label::new(RichText::new(line).color(TEXT_SECONDARY).size(11.0)).wrap(),
                    );
                }
            });

        ui.add_space(4.0);
        ui.add(
            egui::Label::new(
                RichText::new(format!(
                    "Phiên này: P{slot} · nguồn tiếng Router PCM 127.0.0.1:{port} (48 kHz stereo). Mỗi phiên P1/P2/P3 có cấu hình Discord riêng.",
                ))
                .color(TEXT_MUTED)
                .size(11.0),
            )
            .wrap(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_ui_starts_with_no_pending_work() {
        let ui = DiscordUi::new();
        assert!(!ui.discovering);
        assert!(ui.discovery_rx.is_none());
        assert!(ui.targets.is_empty());
        assert!(ui.auto_join_attempted);
        assert!(!ui.config.auto_join);
    }
}
