//! Settings → Discord tab: official Discord bot voice (audio only).
//!
//! The controller owns the worker thread; this module only holds UI state and
//! persists the bot config next to the profile's other private data
//! (`.userdata\discord_voice.json`, per profile via userdata_dir).

use super::*;
use studio_discord::{DiscordConfig, DiscordController, VoiceState};

pub(in crate::app) struct DiscordUi {
    pub config: DiscordConfig,
    pub controller: DiscordController,
    loaded: bool,
    show_token: bool,
    /// (message, is_error)
    notice: Option<(String, bool)>,
}

impl DiscordUi {
    pub(in crate::app) fn new() -> Self {
        Self {
            config: DiscordConfig::default(),
            controller: DiscordController::new(),
            loaded: false,
            show_token: false,
            notice: None,
        }
    }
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

    pub(in crate::app) fn ui_discord_settings(&mut self, ui: &mut egui::Ui) {
        self.ensure_discord_loaded();
        self.discord.controller.poll();

        let slot = {
            let raw = studio_core::bridge_client::active_profile_slot();
            if (1..=3).contains(&raw) { raw } else { 1 }
        };
        let port = self.discord.config.port_for_slot(slot);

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
                    "Bot Discord vào kênh voice của server và phát đúng luồng tiếng mà phiên này đang gửi lên TikTok (giọng mic đã xử lý + tiếng LANStream). Không có hình, không phải Go Live — người xem chỉ cần vào kênh voice là nghe.",
                )
                .color(TEXT_SECONDARY)
                .size(12.0),
            )
            .wrap(),
        );
        ui.add_space(6.0);

        egui::CollapsingHeader::new(RichText::new("Cách tạo bot & lấy ID (làm 1 lần)").size(12.0))
            .default_open(false)
            .show(ui, |ui| {
                for line in [
                    "1. Vào discord.com/developers/applications → New Application → mục Bot → Reset Token → copy token dán vào ô Bot Token.",
                    "2. Mời bot vào server: OAuth2 → URL Generator → scope bot → quyền View Channels, Connect, Speak → mở URL, chọn server của bạn.",
                    "3. Bật Developer Mode trong Discord (User Settings → Advanced) → chuột phải server → Copy Server ID; chuột phải kênh voice → Copy Channel ID.",
                    "4. Bot chỉ vào được kênh voice của server (không gọi DM được). Bạn phải có quyền Manage Server để mời bot.",
                    "5. Bấm Vào kênh voice. Bot sẽ xuất hiện trong kênh; bạn bè vào kênh đó là nghe. Cần TP Audio Router đang chạy để có tiếng.",
                ] {
                    ui.add(
                        egui::Label::new(RichText::new(line).color(TEXT_SECONDARY).size(11.5)).wrap(),
                    );
                }
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Token được lưu cục bộ trong .userdata\\discord_voice.json của phiên này — không chia sẻ thư mục .userdata hay token cho người khác.",
                        )
                        .color(TEXT_MUTED)
                        .size(11.0),
                    )
                    .wrap(),
                );
            });

        ui.add_space(6.0);
        ui.label(RichText::new("Bot Token").color(TEXT_SECONDARY).size(11.5));
        ui.add(
            egui::TextEdit::singleline(&mut self.discord.config.token)
                .password(!self.discord.show_token)
                .hint_text("Dán token của bot...")
                .desired_width(f32::INFINITY)
                .font(egui::FontId::monospace(12.0)),
        );
        ui.checkbox(
            &mut self.discord.show_token,
            RichText::new("Hiện token").size(11.5),
        );
        ui.add_space(2.0);

        ui.label(
            RichText::new("Server (Guild) ID")
                .color(TEXT_SECONDARY)
                .size(11.5),
        );
        ui.add(
            egui::TextEdit::singleline(&mut self.discord.config.guild_id)
                .hint_text("ID dạng số của server Discord")
                .desired_width(f32::INFINITY)
                .font(egui::FontId::monospace(12.0)),
        );
        ui.add_space(2.0);

        ui.label(
            RichText::new("Voice Channel ID")
                .color(TEXT_SECONDARY)
                .size(11.5),
        );
        ui.add(
            egui::TextEdit::singleline(&mut self.discord.config.channel_id)
                .hint_text("ID dạng số của kênh voice — bot sẽ vào kênh này")
                .desired_width(f32::INFINITY)
                .font(egui::FontId::monospace(12.0)),
        );
        ui.add_space(4.0);

        ui.add(
            egui::Label::new(
                RichText::new(format!(
                    "Phiên này: P{slot} · nguồn tiếng Router PCM 127.0.0.1:{port} (48 kHz stereo). Mỗi phiên P1/P2/P3 cấu hình Discord riêng; nhập cùng token và kênh khác nhau nếu muốn mỗi phiên vào một kênh."
                ))
                .color(TEXT_SECONDARY)
                .size(11.5),
            )
            .wrap(),
        );
        ui.add_space(6.0);

        let active = self.discord.controller.is_active();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !active,
                    egui::Button::new(RichText::new("Lưu cấu hình").size(12.0)),
                )
                .clicked()
            {
                self.discord.config.token = self.discord.config.normalized_token();
                self.discord.config.guild_id = self.discord.config.guild_id.trim().to_string();
                self.discord.config.channel_id = self.discord.config.channel_id.trim().to_string();
                if self.save_discord_config() {
                    self.discord.notice =
                        Some(("Đã lưu cấu hình Discord cho phiên này.".to_string(), false));
                }
            }
            if ui
                .add_enabled(
                    !active,
                    egui::Button::new(RichText::new("Vào kênh voice").size(12.0)),
                )
                .clicked()
            {
                self.discord.config.token = self.discord.config.normalized_token();
                self.discord.config.guild_id = self.discord.config.guild_id.trim().to_string();
                self.discord.config.channel_id = self.discord.config.channel_id.trim().to_string();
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
    }
}
