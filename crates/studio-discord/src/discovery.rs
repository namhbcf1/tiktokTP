//! Discord voice-room discovery for the simplified setup flow.
//!
//! Discord has no official way to mint a bot token from a QR login: bot tokens
//! only come from the Developer Portal (or a bot reset there). What we *can*
//! automate is everything after the token is pasted once: find the servers the
//! bot is in, list the voice channels it may join (View Channels + Connect +
//! Speak), pick the saved/preferred room and join it. This module owns those
//! REST calls and the pure permission/selection helpers behind them.

use std::future::IntoFuture;
use std::time::Duration;
use twilight_http::Client as HttpClient;
use twilight_model::channel::ChannelType;
use twilight_model::channel::permission_overwrite::{PermissionOverwrite, PermissionOverwriteType};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

const ADMINISTRATOR: u64 = 1 << 3;
const VIEW_CHANNEL: u64 = 1 << 10;
const CONNECT: u64 = 1 << 20;
const SPEAK: u64 = 1 << 21;

/// Permissions needed to join and play audio in a voice channel:
/// View Channels (1024) + Connect (1048576) + Speak (2097152).
pub const BOT_INVITE_PERMISSIONS: u64 = VIEW_CHANNEL | CONNECT | SPEAK;

/// Discord Developer Portal: the only official place to create an application
/// and copy/reset its bot token.
pub const DEVELOPER_PORTAL_URL: &str = "https://discord.com/developers/applications";

/// A voice channel the bot is allowed to join.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceChannel {
    pub guild_id: u64,
    pub guild_name: String,
    pub channel_id: u64,
    pub channel_name: String,
    pub position: i32,
}

impl VoiceChannel {
    pub fn label(&self) -> String {
        format!("{} → #{}", self.guild_name, self.channel_name)
    }
}

/// Result of a token-only discovery pass.
#[derive(Clone, Debug)]
pub struct DiscoveryOutcome {
    pub bot_name: String,
    pub bot_id: u64,
    /// Number of servers the bot is currently a member of.
    pub guild_count: usize,
    /// Joinable voice channels, sorted by server name and channel position.
    pub channels: Vec<VoiceChannel>,
}

/// Trimmed token without an accidental `Bot ` prefix.
pub fn normalize_token(raw: &str) -> String {
    let t = raw.trim();
    let t = t
        .strip_prefix("Bot ")
        .or_else(|| t.strip_prefix("bot "))
        .unwrap_or(t);
    t.trim().to_string()
}

fn base64url_value(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some((byte - b'A') as u32),
        b'a'..=b'z' => Some((byte - b'a' + 26) as u32),
        b'0'..=b'9' => Some((byte - b'0' + 52) as u32),
        b'-' | b'_' => Some(63),
        _ => None,
    }
}

/// Minimal base64url (unpadded) decoder; enough for the bot id prefix.
fn decode_base64url(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in input.as_bytes() {
        if byte == b'=' {
            break;
        }
        let value = base64url_value(byte)?;
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

/// Bot tokens start with `base64url(bot_user_id)`; for bot accounts the user
/// id is also the application id used in the OAuth2 invite URL.
pub fn bot_id_from_token(token: &str) -> Option<u64> {
    let token = normalize_token(token);
    let first = token.split('.').next()?.trim();
    if first.is_empty() {
        return None;
    }
    let decoded = decode_base64url(first)?;
    let text = std::str::from_utf8(&decoded).ok()?;
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>().ok().filter(|id| *id > 0)
}

/// Official OAuth2 URL that adds the bot to a server with just the voice
/// permissions tiktokTP needs. The user picks the server and authorizes.
pub fn invite_url_for_client_id(client_id: u64) -> String {
    format!(
        "https://discord.com/oauth2/authorize?client_id={client_id}&scope=bot&permissions={BOT_INVITE_PERMISSIONS}"
    )
}

/// Invite URL derived from the token, if the token has the usual bot shape.
pub fn invite_url_from_token(token: &str) -> Option<String> {
    bot_id_from_token(token).map(invite_url_for_client_id)
}

fn can_join(permissions: u64) -> bool {
    permissions & ADMINISTRATOR != 0
        || permissions & BOT_INVITE_PERMISSIONS == BOT_INVITE_PERMISSIONS
}

/// Discord's channel permission calculation for a guild member:
/// base guild permissions (everyone + roles, or owner/admin), then the
/// `@everyone` overwrite, then accumulated role overwrites, then the member
/// overwrite. Administrators bypass channel overwrites entirely.
pub fn compute_channel_permissions(
    guild_id: u64,
    bot_id: u64,
    base: u64,
    bot_roles: &[u64],
    overwrites: &[PermissionOverwrite],
) -> u64 {
    if base & ADMINISTRATOR != 0 {
        return base;
    }
    let mut permissions = base;
    let mut role_allow: u64 = 0;
    let mut role_deny: u64 = 0;
    let mut member_overwrite: Option<&PermissionOverwrite> = None;

    for overwrite in overwrites {
        let target = overwrite.id.get();
        match overwrite.kind {
            PermissionOverwriteType::Role if target == guild_id => {
                // Channel overwrites can never grant Administrator.
                permissions = (permissions & !overwrite.deny.bits())
                    | (overwrite.allow.bits() & !ADMINISTRATOR);
            }
            PermissionOverwriteType::Role if bot_roles.contains(&target) => {
                role_allow |= overwrite.allow.bits() & !ADMINISTRATOR;
                role_deny |= overwrite.deny.bits();
            }
            PermissionOverwriteType::Member if target == bot_id => {
                member_overwrite = Some(overwrite);
            }
            _ => {}
        }
    }
    permissions = (permissions & !role_deny) | role_allow;
    if let Some(overwrite) = member_overwrite {
        permissions =
            (permissions & !overwrite.deny.bits()) | (overwrite.allow.bits() & !ADMINISTRATOR);
    }
    permissions
}

fn keyword_score(name: &str) -> u8 {
    let lower = name.to_lowercase();
    let mut score = 0;
    if lower.contains("live") || lower.contains("stream") || lower.contains("tiktok") {
        score += 4;
    }
    if lower.contains("voice") {
        score += 1;
    }
    score
}

/// Pick the room to join automatically: the saved channel when it is still
/// joinable, otherwise a channel whose name says live/stream/tiktok, otherwise
/// the first joinable channel. A manual choice in the UI always wins because
/// it is saved into the config first.
pub fn pick_voice_channel<'a>(
    channels: &'a [VoiceChannel],
    saved_channel_id: Option<&str>,
) -> Option<&'a VoiceChannel> {
    if channels.is_empty() {
        return None;
    }
    let saved = saved_channel_id.and_then(|value| value.trim().parse::<u64>().ok());
    if let Some(id) = saved
        && let Some(found) = channels.iter().find(|channel| channel.channel_id == id)
    {
        return Some(found);
    }
    let mut best: Option<&VoiceChannel> = None;
    let mut best_score = 0u8;
    for channel in channels {
        let score = keyword_score(&channel.channel_name);
        if score > best_score {
            best = Some(channel);
            best_score = score;
        }
    }
    Some(best.unwrap_or(&channels[0]))
}

async fn with_timeout<F, T>(future: F) -> Result<T, String>
where
    F: IntoFuture<Output = Result<T, twilight_http::Error>>,
{
    tokio::time::timeout(REQUEST_TIMEOUT, future.into_future())
        .await
        .map_err(|_| "Discord không phản hồi kịp (hết thời gian chờ).".to_string())?
        .map_err(|e| format!("Discord API lỗi: {e}"))
}

/// REST discovery using an already authenticated client. `bot_id`/`bot_name`
/// come from `GET /users/@me`.
pub async fn discover_guilds(
    http: &HttpClient,
    bot_id: u64,
    bot_name: &str,
) -> Result<DiscoveryOutcome, String> {
    let guilds_response = with_timeout(http.current_user_guilds())
        .await
        .map_err(|e| format!("Không lấy được danh sách server của bot: {e}"))?;
    let guilds = guilds_response
        .model()
        .await
        .map_err(|e| format!("Không đọc được danh sách server của bot: {e}"))?;
    let guild_count = guilds.len();
    let mut channels: Vec<VoiceChannel> = Vec::new();

    for guild in &guilds {
        let guild_id = guild.id.get();
        let guild_channels = match tokio::time::timeout(REQUEST_TIMEOUT, async {
            http.guild_channels(guild.id)
                .await
                .map_err(|_| ())?
                .model()
                .await
                .map_err(|_| ())
        })
        .await
        {
            Ok(Ok(list)) => list,
            // One server with missing access must not hide the rooms in the others.
            _ => continue,
        };
        let bot_roles: Vec<u64> = match tokio::time::timeout(REQUEST_TIMEOUT, async {
            http.current_user_guild_member(guild.id)
                .await
                .map_err(|_| ())?
                .model()
                .await
                .map_err(|_| ())
        })
        .await
        {
            Ok(Ok(member)) => member.roles.iter().map(|id| id.get()).collect(),
            _ => Vec::new(),
        };
        // `/users/@me/guilds` returns base guild permissions for this bot.
        let base = if guild.owner {
            u64::MAX
        } else {
            guild.permissions.bits()
        };
        for channel in guild_channels {
            if channel.kind != ChannelType::GuildVoice {
                continue;
            }
            let overwrites = channel.permission_overwrites.as_deref().unwrap_or(&[]);
            let permissions =
                compute_channel_permissions(guild_id, bot_id, base, &bot_roles, overwrites);
            if !can_join(permissions) {
                continue;
            }
            channels.push(VoiceChannel {
                guild_id,
                guild_name: guild.name.clone(),
                channel_id: channel.id.get(),
                channel_name: channel
                    .name
                    .unwrap_or_else(|| format!("voice-{}", channel.id.get())),
                position: channel.position.unwrap_or(i32::MAX),
            });
        }
    }

    channels.sort_by(|a, b| {
        a.guild_name
            .to_lowercase()
            .cmp(&b.guild_name.to_lowercase())
            .then(a.position.cmp(&b.position))
            .then(a.channel_id.cmp(&b.channel_id))
    });

    Ok(DiscoveryOutcome {
        bot_name: bot_name.to_string(),
        bot_id,
        guild_count,
        channels,
    })
}

/// Validate a bot token with `GET /users/@me`, then discover joinable rooms.
pub async fn discover_voice_channels(token: &str) -> Result<DiscoveryOutcome, String> {
    let token = normalize_token(token);
    if token.len() < 20 || token.contains(char::is_whitespace) {
        return Err("Bot Token trông không hợp lệ.".to_string());
    }
    let http = HttpClient::new(token);
    let me = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let response = http
            .current_user()
            .await
            .map_err(|e| format!("Discord từ chối đăng nhập bot: {e}"))?;
        response
            .model()
            .await
            .map_err(|e| format!("Không đọc được thông tin bot: {e}"))
    })
    .await
    .map_err(|_| "Hết thời gian đăng nhập Discord.".to_string())??;
    discover_guilds(&http, me.id.get(), &me.name).await
}

/// Blocking wrapper for the egui discovery worker thread.
pub fn discover_voice_channels_blocking(token: &str) -> Result<DiscoveryOutcome, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("Không tạo được runtime: {e}"))?;
    runtime.block_on(discover_voice_channels(token))
}

/// Friendly error when discovery found no joinable room.
pub fn empty_channels_message(outcome: &DiscoveryOutcome) -> String {
    if outcome.guild_count == 0 {
        format!(
            "Bot @{} chưa ở server nào. Bấm 'Mời bot vào server', chọn server của bạn rồi bấm 'Vào kênh voice' lại.",
            outcome.bot_name
        )
    } else {
        format!(
            "Bot @{} đã ở {} server nhưng không có kênh voice nào bot được phép Xem + Kết nối + Nói. Kiểm tra quyền của bot trong server.",
            outcome.bot_name, outcome.guild_count
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use twilight_model::guild::Permissions;
    use twilight_model::id::Id;

    fn overwrite(
        id: u64,
        kind: PermissionOverwriteType,
        allow: Permissions,
        deny: Permissions,
    ) -> PermissionOverwrite {
        PermissionOverwrite {
            allow,
            deny,
            id: Id::new(id),
            kind,
        }
    }

    fn channel(
        guild_id: u64,
        guild: &str,
        channel_id: u64,
        name: &str,
        position: i32,
    ) -> VoiceChannel {
        VoiceChannel {
            guild_id,
            guild_name: guild.to_string(),
            channel_id,
            channel_name: name.to_string(),
            position,
        }
    }

    #[test]
    fn bot_token_prefix_decodes_to_application_id_and_invite_url() {
        // base64url("123456789012345678") = MTIzNDU2Nzg5MDEyMzQ1Njc4
        let token = "Bot MTIzNDU2Nzg5MDEyMzQ1Njc4.Gabcde.signed-part";
        assert_eq!(bot_id_from_token(token), Some(123_456_789_012_345_678));
        assert_eq!(
            invite_url_from_token(token).unwrap(),
            "https://discord.com/oauth2/authorize?client_id=123456789012345678&scope=bot&permissions=3146752"
        );
        assert_eq!(bot_id_from_token("not-a-bot-token"), None);
        assert_eq!(invite_url_from_token(""), None);
    }

    #[test]
    fn permissions_require_view_connect_speak() {
        assert_eq!(BOT_INVITE_PERMISSIONS, 3_146_752);
        let ok = VIEW_CHANNEL | CONNECT | SPEAK;
        assert!(can_join(ok));
        assert!(!can_join(VIEW_CHANNEL | CONNECT));
        assert!(!can_join(VIEW_CHANNEL | SPEAK));
        assert!(can_join(ADMINISTRATOR));
    }

    #[test]
    fn overwrite_order_everyone_then_roles_then_member() {
        let guild_id = 1_000;
        let bot_id = 2_000;
        let role_a = 3_000;
        let ok = VIEW_CHANNEL | CONNECT | SPEAK;

        // @everyone denies Connect, role A allows it -> allowed again.
        let overwrites = vec![
            overwrite(
                guild_id,
                PermissionOverwriteType::Role,
                Permissions::empty(),
                Permissions::CONNECT,
            ),
            overwrite(
                role_a,
                PermissionOverwriteType::Role,
                Permissions::CONNECT,
                Permissions::empty(),
            ),
        ];
        let effective = compute_channel_permissions(guild_id, bot_id, ok, &[role_a], &overwrites);
        assert!(can_join(effective));

        // A member-specific deny of Speak wins over role allows.
        let overwrites = vec![
            overwrite(
                role_a,
                PermissionOverwriteType::Role,
                Permissions::all(),
                Permissions::empty(),
            ),
            overwrite(
                bot_id,
                PermissionOverwriteType::Member,
                Permissions::empty(),
                Permissions::SPEAK,
            ),
        ];
        let effective = compute_channel_permissions(guild_id, bot_id, ok, &[role_a], &overwrites);
        assert!(!can_join(effective));

        // Unrelated role/member overwrites are ignored.
        let overwrites = vec![
            overwrite(
                3_001,
                PermissionOverwriteType::Role,
                Permissions::empty(),
                Permissions::CONNECT,
            ),
            overwrite(
                9_999,
                PermissionOverwriteType::Member,
                Permissions::empty(),
                Permissions::CONNECT,
            ),
        ];
        let effective = compute_channel_permissions(guild_id, bot_id, ok, &[role_a], &overwrites);
        assert!(can_join(effective));

        // Administrators bypass channel overwrites.
        let overwrites = vec![overwrite(
            guild_id,
            PermissionOverwriteType::Role,
            Permissions::empty(),
            Permissions::all(),
        )];
        let effective = compute_channel_permissions(
            guild_id,
            bot_id,
            Permissions::all().bits(),
            &[],
            &overwrites,
        );
        assert!(can_join(effective));
    }

    #[test]
    fn pick_voice_channel_prefers_saved_then_live_named_then_first() {
        let rooms = vec![
            channel(1, "Server", 10, "General", 0),
            channel(1, "Server", 11, "Voice 1", 1),
            channel(1, "Server", 12, "TikTok LIVE", 2),
        ];
        assert_eq!(
            pick_voice_channel(&rooms, Some("10")).unwrap().channel_id,
            10
        );
        assert_eq!(
            pick_voice_channel(&rooms, Some("999")).unwrap().channel_id,
            12
        );
        assert_eq!(pick_voice_channel(&rooms, None).unwrap().channel_id, 12);

        let generic = vec![
            channel(1, "Server", 20, "General", 0),
            channel(1, "Server", 21, "Voice 1", 1),
        ];
        assert_eq!(pick_voice_channel(&generic, None).unwrap().channel_id, 21);
        assert_eq!(pick_voice_channel(&[], None), None);
    }

    #[test]
    fn labels_combine_server_and_channel_names() {
        let room = channel(1, "My Server", 2, "Live", 0);
        assert_eq!(room.label(), "My Server → #Live");
        assert_eq!(normalize_token("  Bot abc.def  "), "abc.def");
    }
}
