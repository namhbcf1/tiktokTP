//! Discord voice integration for tiktokTP.
//!
//! Official bot voice connection (no self-bot, no video, no Go Live):
//! the bot logs in with its bot token, joins one server voice channel and
//! plays the PCM mix that TP Audio Router serves on localhost for the
//! selected tiktokTP profile slot (ports `port_base + slot`, default
//! 47611..47613, wire format: u32 LE frame count + interleaved stereo
//! f32 LE frames, 48 kHz).
//!
//! Songbird handles the Discord voice gateway/UDP/Opus pipeline; this crate
//! owns the lifecycle (thread + tokio runtime), the router TCP feed, the
//! PCM ring buffer that Songbird reads through `RawAdapter`, and the
//! thread-safe status snapshot polled by the egui UI.

pub mod discovery;
pub use discovery::{
    BOT_INVITE_PERMISSIONS, DEVELOPER_PORTAL_URL, DiscoveryOutcome, VoiceChannel,
    bot_id_from_token, discover_voice_channels_blocking, empty_channels_message,
    invite_url_for_client_id, invite_url_from_token, pick_voice_channel,
};
use discovery::{
    discover_guilds, empty_channels_message as empty_rooms_error, pick_voice_channel as pick_room,
};

use serde::{Deserialize, Serialize};
use songbird::Songbird;
use songbird::input::core::io::MediaSource;
use songbird::input::{Input, RawAdapter};
use songbird::shards::TwilightMap;
use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::task::JoinSet;
use twilight_gateway::{EventTypeFlags, Intents, StreamExt as _};
use twilight_http::Client as HttpClient;
use twilight_model::id::Id;
use twilight_model::id::marker::GuildMarker;

pub const DEFAULT_PORT_BASE: u16 = 47610;
pub const SAMPLE_RATE: u32 = 48_000;
const MAX_PACKET_FRAMES: usize = 9_600; // 200 ms per packet ceiling (router sends 480)
const ROUTER_RETRY_MS: u64 = 700;
const LOGIN_TIMEOUT: Duration = Duration::from_secs(25);
const JOIN_TIMEOUT: Duration = Duration::from_secs(35);
const RING_CAPACITY_SECONDS_NUM: usize = 3; // 1.5 s = 3/2
const RING_CAPACITY_SECONDS_DEN: usize = 2;
const BYTES_PER_SECOND: usize = 48_000 * 2 * 4;

/// Persisted Discord voice settings (one file per tiktokTP profile/userdata).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DiscordConfig {
    /// Bot token from the Discord Developer Portal. Stored locally only.
    pub token: String,
    /// Server (guild) ID that contains the voice channel.
    pub guild_id: String,
    /// Voice channel ID the bot should join.
    pub channel_id: String,
    /// TP Audio Router PCM port base (slot N listens on base + N).
    pub port_base: u16,
    /// Join the saved/preferred voice channel automatically when this profile opens.
    pub auto_join: bool,
}

impl Default for DiscordConfig {
    fn default() -> Self {
        Self {
            token: String::new(),
            guild_id: String::new(),
            channel_id: String::new(),
            port_base: DEFAULT_PORT_BASE,
            auto_join: false,
        }
    }
}

impl DiscordConfig {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
        std::fs::write(path, json)
    }

    /// Router PCM port for a tiktokTP profile slot (1..=3; others clamp to 1).
    pub fn port_for_slot(&self, slot: u8) -> u16 {
        let base = if self.port_base == 0 {
            DEFAULT_PORT_BASE
        } else {
            self.port_base
        };
        let slot = if (1..=3).contains(&slot) { slot } else { 1 };
        base.saturating_add(slot as u16)
    }

    /// Trimmed token without an accidental `Bot ` prefix.
    pub fn normalized_token(&self) -> String {
        let t = self.token.trim();
        let t = t
            .strip_prefix("Bot ")
            .or_else(|| t.strip_prefix("bot "))
            .unwrap_or(t);
        t.trim().to_string()
    }

    /// Returns (guild, channel) numeric IDs or a user-facing Vietnamese error.
    pub fn parsed_ids(&self) -> Result<(u64, u64), String> {
        let parse = |raw: &str, what: &str| -> Result<u64, String> {
            let v = raw.trim();
            if v.is_empty() {
                return Err(format!("Chưa nhập {what}."));
            }
            v.parse::<u64>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("{what} không hợp lệ (phải là dãy số Discord copy từ app)."))
        };
        Ok((
            parse(&self.guild_id, "Server (Guild) ID")?,
            parse(&self.channel_id, "Voice Channel ID")?,
        ))
    }

    /// `None` when both IDs are blank, which means "find a voice room
    /// automatically from the bot token". A partially filled pair is an error.
    pub fn parsed_ids_optional(&self) -> Result<Option<(u64, u64)>, String> {
        if self.guild_id.trim().is_empty() && self.channel_id.trim().is_empty() {
            Ok(None)
        } else {
            self.parsed_ids().map(Some)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceState {
    Stopped,
    Connecting,
    Connected,
    Error,
}

#[derive(Clone, Debug)]
pub struct VoiceStatus {
    pub state: VoiceState,
    pub message: String,
    pub bot_name: String,
    /// Audio frames received from the router since the session started.
    pub router_frames: u64,
}

impl Default for VoiceStatus {
    fn default() -> Self {
        Self {
            state: VoiceState::Stopped,
            message: "Chưa vào kênh voice.".to_string(),
            bot_name: String::new(),
            router_frames: 0,
        }
    }
}

/// Shared PCM ring between the router TCP reader thread and Songbird's
/// blocking input thread. `RawAdapter` needs a `Read + Seek + Send + Sync`
/// source with no known end; when the ring is temporarily empty we emit
/// silence so the track stays alive, and after `close()` we return EOF.
struct RingState {
    buf: VecDeque<u8>,
    closed: bool,
}

struct PcmRing {
    capacity: usize,
    state: Mutex<RingState>,
    cv: Condvar,
    dropped_bytes: AtomicU64,
    frames_pushed: AtomicU64,
}

impl PcmRing {
    fn new() -> Arc<Self> {
        let capacity = BYTES_PER_SECOND * RING_CAPACITY_SECONDS_NUM / RING_CAPACITY_SECONDS_DEN;
        Arc::new(Self {
            capacity,
            state: Mutex::new(RingState {
                buf: VecDeque::new(),
                closed: false,
            }),
            cv: Condvar::new(),
            dropped_bytes: AtomicU64::new(0),
            frames_pushed: AtomicU64::new(0),
        })
    }

    fn push(&self, data: &[u8]) {
        let mut st = match self.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if st.closed || data.is_empty() {
            return;
        }
        // Bound latency: if the consumer falls behind, discard the oldest audio.
        let overflow = (st.buf.len() + data.len()).saturating_sub(self.capacity);
        if overflow > 0 {
            let drop = overflow.min(st.buf.len());
            st.buf.drain(..drop);
            self.dropped_bytes.fetch_add(drop as u64, Ordering::Relaxed);
        }
        st.buf.extend(data);
        self.frames_pushed
            .fetch_add((data.len() / 8) as u64, Ordering::Relaxed);
        self.cv.notify_all();
    }

    fn close(&self) {
        let mut st = match self.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        st.closed = true;
        self.cv.notify_all();
    }

    fn is_closed(&self) -> bool {
        match self.state.lock() {
            Ok(g) => g.closed,
            Err(p) => p.into_inner().closed,
        }
    }

    fn frames_pushed(&self) -> u64 {
        self.frames_pushed.load(Ordering::Relaxed)
    }
}

struct PcmPipe {
    ring: Arc<PcmRing>,
}

impl Read for PcmPipe {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let mut st = match self.ring.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if st.buf.is_empty() && !st.closed {
            // Wait briefly for real router audio (router delivers every 10 ms).
            let (guard, _) = match self.ring.cv.wait_timeout(st, Duration::from_millis(120)) {
                Ok(v) => v,
                Err(p) => p.into_inner(),
            };
            st = guard;
        }
        if !st.buf.is_empty() {
            let n = out.len().min(st.buf.len());
            let (first, second) = st.buf.as_slices();
            if first.len() >= n {
                out[..n].copy_from_slice(&first[..n]);
            } else {
                let f = first.len();
                out[..f].copy_from_slice(first);
                out[f..n].copy_from_slice(&second[..n - f]);
            }
            st.buf.drain(..n);
            return Ok(n);
        }
        if st.closed {
            return Ok(0);
        }
        // Underrun: silence keeps the Songbird track alive until the router is back.
        let n = out.len().min(8_192);
        out[..n].fill(0);
        Ok(n)
    }
}

impl Seek for PcmPipe {
    fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
        Err(io::Error::new(
            ErrorKind::Unsupported,
            "live PCM stream is not seekable",
        ))
    }
}

impl MediaSource for PcmPipe {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

enum VoiceCommand {
    Stop,
}

/// Controller owned by the UI. Cheap to poll: `status()` clones a small snapshot.
pub struct DiscordController {
    status: Arc<Mutex<VoiceStatus>>,
    cmd_tx: Option<UnboundedSender<VoiceCommand>>,
    thread: Option<JoinHandle<()>>,
}

impl Default for DiscordController {
    fn default() -> Self {
        Self::new()
    }
}

impl DiscordController {
    pub fn new() -> Self {
        Self {
            status: Arc::new(Mutex::new(VoiceStatus::default())),
            cmd_tx: None,
            thread: None,
        }
    }

    pub fn is_active(&self) -> bool {
        self.thread.is_some()
    }

    pub fn status(&self) -> VoiceStatus {
        match self.status.lock() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    /// Reap a finished worker thread. Call once per UI frame.
    pub fn poll(&mut self) {
        if self.thread.as_ref().is_some_and(|h| h.is_finished()) {
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
            self.cmd_tx = None;
            let mut st = match self.status.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if matches!(st.state, VoiceState::Connecting | VoiceState::Connected) {
                st.state = VoiceState::Stopped;
                st.message = "Đã dừng Discord voice.".to_string();
            }
        }
    }

    /// Validate config, start the worker thread, return immediately.
    pub fn start(&mut self, cfg: DiscordConfig, slot: u8) -> Result<(), String> {
        if self.thread.is_some() {
            return Err("Discord voice đang chạy — bấm Rời kênh trước khi vào lại.".to_string());
        }
        let token = cfg.normalized_token();
        if token.is_empty() {
            return Err("Chưa nhập Bot Token.".to_string());
        }
        if token.len() < 20 || token.contains(char::is_whitespace) {
            return Err("Bot Token trông không hợp lệ.".to_string());
        }
        {
            let mut st = match self.status.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            st.state = VoiceState::Connecting;
            st.message = "Đang đăng nhập bot Discord...".to_string();
            st.bot_name.clear();
            st.router_frames = 0;
        }
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let status = Arc::clone(&self.status);
        let handle = std::thread::Builder::new()
            .name("tp-discord-voice".to_string())
            .spawn(move || {
                let status_thread = Arc::clone(&status);
                let rt = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .thread_name("tp-discord-rt")
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        set_status(
                            &status,
                            VoiceState::Error,
                            format!("Không tạo được runtime: {e}"),
                            None,
                        );
                        return;
                    }
                };
                let result = rt.block_on(run_voice(cfg, slot, rx, Arc::clone(&status)));
                match result {
                    Ok(()) => set_status(
                        &status_thread,
                        VoiceState::Stopped,
                        "Đã rời kênh voice.".to_string(),
                        None,
                    ),
                    Err(e) => set_status(&status_thread, VoiceState::Error, e, None),
                }
            })
            .map_err(|e| format!("Không tạo được luồng Discord: {e}"))?;
        self.cmd_tx = Some(tx);
        self.thread = Some(handle);
        Ok(())
    }

    /// Ask the worker to leave the channel; the thread exits on its own.
    pub fn stop(&mut self) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(VoiceCommand::Stop);
        }
    }
}

impl Drop for DiscordController {
    fn drop(&mut self) {
        self.stop();
    }
}

fn set_status(
    status: &Arc<Mutex<VoiceStatus>>,
    state: VoiceState,
    message: impl Into<String>,
    bot_name: Option<String>,
) {
    let mut st = match status.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    st.state = state;
    st.message = message.into();
    if let Some(name) = bot_name {
        st.bot_name = name;
    }
}

fn update_router_frames(status: &Arc<Mutex<VoiceStatus>>, frames: u64) {
    let mut st = match status.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    st.router_frames = frames;
}

async fn run_voice(
    cfg: DiscordConfig,
    slot: u8,
    mut stop_rx: UnboundedReceiver<VoiceCommand>,
    status: Arc<Mutex<VoiceStatus>>,
) -> Result<(), String> {
    let token = cfg.normalized_token();
    let requested_ids = cfg.parsed_ids_optional()?;

    // 1) REST login check: GET /users/@me with the bot token.
    let http = HttpClient::new(token.clone());
    let me = tokio::time::timeout(LOGIN_TIMEOUT, async {
        let resp = http
            .current_user()
            .await
            .map_err(|e| format!("Discord từ chối đăng nhập bot: {e}"))?;
        resp.model()
            .await
            .map_err(|e| format!("Không đọc được thông tin bot: {e}"))
    })
    .await
    .map_err(|_| "Hết thời gian đăng nhập Discord.".to_string())??;
    let bot_name = me.name.clone();
    let bot_id = me.id.get();
    set_status(
        &status,
        VoiceState::Connecting,
        format!("Đã đăng nhập bot @{bot_name} — đang chuẩn bị kênh voice..."),
        Some(bot_name.clone()),
    );

    // 1b) Token-only mode: find the server/voice room automatically.
    let (guild_raw, channel_raw, room_label) = match requested_ids {
        Some((guild, channel)) => (guild, channel, String::new()),
        None => {
            set_status(
                &status,
                VoiceState::Connecting,
                "Đang tự tìm server & kênh voice phù hợp...".to_string(),
                Some(bot_name.clone()),
            );
            let outcome = discover_guilds(&http, bot_id, &bot_name).await?;
            if outcome.channels.is_empty() {
                return Err(empty_rooms_error(&outcome));
            }
            let picked = pick_room(&outcome.channels, Some(cfg.channel_id.as_str()))
                .ok_or_else(|| "Không tìm thấy kênh voice phù hợp.".to_string())?;
            (picked.guild_id, picked.channel_id, picked.label())
        }
    };
    let channel_nz = NonZeroU64::new(channel_raw).ok_or("Voice Channel ID phải khác 0.")?;
    let guild_id = Id::<GuildMarker>::new(guild_raw);
    let room_suffix = if room_label.is_empty() {
        String::new()
    } else {
        format!(" · {room_label}")
    };

    // 2) Gateway (sharded, recommended) + Songbird voice driver.
    let intents = Intents::GUILD_VOICE_STATES;
    let gateway_cfg = twilight_gateway::Config::new(token.clone(), intents);
    let shards = tokio::time::timeout(LOGIN_TIMEOUT, async {
        twilight_gateway::create_recommended(&http, gateway_cfg, |_, builder| builder.build())
            .await
            .map(|iter| iter.collect::<Vec<_>>())
            .map_err(|e| format!("Không tạo được gateway Discord: {e}"))
    })
    .await
    .map_err(|_| "Hết thời gian kết nối gateway Discord.".to_string())??;
    if shards.is_empty() {
        return Err("Discord không trả về shard nào cho bot.".to_string());
    }
    let senders = TwilightMap::new(
        shards
            .iter()
            .map(|s| (s.id().number(), s.sender()))
            .collect(),
    );
    let songbird = Arc::new(Songbird::twilight(Arc::new(senders), me.id));

    let mut tasks: JoinSet<()> = JoinSet::new();
    for mut shard in shards {
        let sb = Arc::clone(&songbird);
        tasks.spawn(async move {
            while let Some(item) = shard.next_event(EventTypeFlags::all()).await {
                match item {
                    Ok(ev) => sb.process(&ev).await,
                    Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
                }
            }
        });
    }

    // 3) Join the voice channel (songbird sends OP4 through the shard and waits
    //    for VOICE_STATE_UPDATE + VOICE_SERVER_UPDATE, UDP IP discovery, etc.).
    set_status(
        &status,
        VoiceState::Connecting,
        format!("Đã chọn kênh voice{room_suffix} — đang kết nối gateway..."),
        None,
    );
    let joined = tokio::time::timeout(JOIN_TIMEOUT, songbird.join(guild_id, channel_nz)).await;
    let call = match joined {
        Ok(Ok(call)) => call,
        Ok(Err(e)) => {
            let msg = match &e {
                songbird::error::JoinError::TimedOut => "Discord không phản hồi yêu cầu vào kênh voice (kiểm tra quyền Connect/Speak và ID kênh).".to_string(),
                songbird::error::JoinError::NoSender => "Gateway Discord chưa sẵn sàng để gửi yêu cầu vào kênh.".to_string(),
                other => format!("Không vào được kênh voice: {other}"),
            };
            tasks.abort_all();
            return Err(msg);
        }
        Err(_) => {
            tasks.abort_all();
            return Err("Hết thời gian vào kênh voice (kiểm tra bot đã vào server, có quyền Connect/Speak và ID kênh đúng chưa).".to_string());
        }
    };

    // 4) Audio: router PCM → ring → RawAdapter (f32 interleaved) → Songbird → Opus/UDP.
    let ring = PcmRing::new();
    let pipe = PcmPipe {
        ring: Arc::clone(&ring),
    };
    let input: Input = RawAdapter::new(pipe, SAMPLE_RATE, 2).into();
    let _track = {
        let mut guard = call.lock().await;
        guard.play_input(input)
    };

    let port = cfg.port_for_slot(slot);
    let ring_feed = Arc::clone(&ring);
    let status_feed = Arc::clone(&status);
    let feed = tokio::spawn(async move {
        loop {
            if ring_feed.is_closed() {
                break;
            }
            match TcpStream::connect(("127.0.0.1", port)).await {
                Ok(mut stream) => {
                    let mut header = [0u8; 4];
                    loop {
                        if ring_feed.is_closed() {
                            break;
                        }
                        if stream.read_exact(&mut header).await.is_err() {
                            break;
                        }
                        let frames = u32::from_le_bytes(header) as usize;
                        if frames == 0 || frames > MAX_PACKET_FRAMES {
                            break;
                        }
                        let mut payload = vec![0u8; frames * 8];
                        if stream.read_exact(&mut payload).await.is_err() {
                            break;
                        }
                        ring_feed.push(&payload);
                        update_router_frames(&status_feed, ring_feed.frames_pushed());
                    }
                }
                Err(_) => {
                    // Router not running yet; ring emits silence and we retry.
                }
            }
            tokio::time::sleep(Duration::from_millis(ROUTER_RETRY_MS)).await;
        }
    });

    set_status(
        &status,
        VoiceState::Connected,
        format!("Đang phát vào kênh voice{room_suffix} (Router PCM P{slot} · cổng {port})."),
        None,
    );

    // 5) Stay connected until Stop is pressed or the voice link disappears.
    let mut end_error: Option<String> = None;
    loop {
        tokio::select! {
            _ = stop_rx.recv() => break,
            _ = tokio::time::sleep(Duration::from_secs(4)) => {
                let connected = { let guard = call.lock().await; guard.current_connection().is_some() };
                if !connected {
                    end_error = Some("Mất kết nối voice Discord — bấm Rời kênh rồi Vào kênh lại.".to_string());
                    break;
                }
                update_router_frames(&status, ring.frames_pushed());
            }
        }
    }

    ring.close();
    let _ = tokio::time::timeout(Duration::from_secs(5), songbird.leave(guild_id)).await;
    feed.abort();
    tasks.abort_all();
    if let Some(err) = end_error {
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_and_port_map() {
        let cfg = DiscordConfig::default();
        assert_eq!(cfg.port_for_slot(1), 47611);
        assert_eq!(cfg.port_for_slot(2), 47612);
        assert_eq!(cfg.port_for_slot(3), 47613);
        // Legacy single-profile (slot 0) maps to P1; out-of-range clamps to P1.
        assert_eq!(cfg.port_for_slot(0), 47611);
        assert_eq!(cfg.port_for_slot(9), 47611);
        let custom = DiscordConfig {
            port_base: 50000,
            ..Default::default()
        };
        assert_eq!(custom.port_for_slot(2), 50002);
    }

    #[test]
    fn config_normalizes_token_prefix_and_validates_ids() {
        let cfg = DiscordConfig {
            token: "  Bot abc.def.ghi  ".into(),
            guild_id: " 123 ".into(),
            channel_id: "456".into(),
            ..Default::default()
        };
        assert_eq!(cfg.normalized_token(), "abc.def.ghi");
        assert_eq!(cfg.parsed_ids().unwrap(), (123, 456));
        let bad = DiscordConfig {
            guild_id: "abc".into(),
            ..Default::default()
        };
        assert!(bad.parsed_ids().is_err());
        let empty = DiscordConfig::default();
        assert!(empty.parsed_ids().is_err());
    }

    #[test]
    fn config_round_trips_through_json_file() {
        let dir = std::env::temp_dir().join(format!("tp-discord-test-{}", std::process::id()));
        let path = dir.join("discord_voice.json");
        let cfg = DiscordConfig {
            token: "tok".into(),
            guild_id: "1".into(),
            channel_id: "2".into(),
            port_base: 47610,
            auto_join: true,
        };
        cfg.save(&path).unwrap();
        assert_eq!(DiscordConfig::load(&path), cfg);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_ids_are_allowed_for_auto_discovery_only_when_both_are_blank() {
        let blank = DiscordConfig::default();
        assert_eq!(blank.parsed_ids_optional().unwrap(), None);
        let partial = DiscordConfig {
            guild_id: "123".into(),
            ..Default::default()
        };
        assert!(partial.parsed_ids_optional().is_err());
        let full = DiscordConfig {
            guild_id: "123".into(),
            channel_id: "456".into(),
            ..Default::default()
        };
        assert_eq!(full.parsed_ids_optional().unwrap(), Some((123, 456)));
    }

    #[test]
    fn legacy_config_without_auto_join_field_still_loads() {
        let dir = std::env::temp_dir().join(format!("tp-discord-legacy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("discord_voice.json");
        std::fs::write(
            &path,
            r#"{"token":"abc","guild_id":"1","channel_id":"2","port_base":47610}"#,
        )
        .unwrap();
        let cfg = DiscordConfig::load(&path);
        assert_eq!(cfg.token, "abc");
        assert!(!cfg.auto_join);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn controller_rejects_incomplete_config_without_spawning() {
        let mut c = DiscordController::new();
        assert!(c.start(DiscordConfig::default(), 1).is_err());
        assert!(!c.is_active());
        let cfg = DiscordConfig {
            token: "short".into(),
            guild_id: "1".into(),
            channel_id: "2".into(),
            ..Default::default()
        };
        assert!(c.start(cfg, 1).is_err());
        assert_eq!(c.status().state, VoiceState::Stopped);
    }

    #[test]
    fn pcm_pipe_streams_router_bytes_in_order() {
        let ring = PcmRing::new();
        let mut pipe = PcmPipe {
            ring: Arc::clone(&ring),
        };
        let payload: Vec<u8> = [0.25f32, -0.5, 0.75, 0.0]
            .iter()
            .flat_map(|f| f.to_le_bytes())
            .collect();
        ring.push(&payload);
        let mut out = vec![0u8; payload.len()];
        let mut got = 0usize;
        while got < out.len() {
            got += pipe.read(&mut out[got..]).unwrap();
        }
        assert_eq!(out, payload);
        // After close, remaining data drains and then EOF.
        ring.close();
        let mut buf = [1u8; 64];
        assert_eq!(pipe.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn pcm_pipe_emits_silence_on_underrun_and_eof_after_close() {
        let ring = PcmRing::new();
        let mut pipe = PcmPipe {
            ring: Arc::clone(&ring),
        };
        let mut buf = [7u8; 1024];
        let n = pipe.read(&mut buf).unwrap();
        assert!(n > 0 && n <= 1024);
        assert!(buf[..n].iter().all(|b| *b == 0));
        ring.close();
        assert_eq!(pipe.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn pcm_ring_bounds_latency_by_dropping_oldest_bytes() {
        let ring = PcmRing::new();
        let cap = ring.capacity;
        let a = vec![1u8; cap / 2];
        let b = vec![2u8; cap];
        ring.push(&a);
        ring.push(&b);
        let st = ring.state.lock().unwrap();
        assert_eq!(st.buf.len(), cap);
        assert!(
            st.buf.iter().all(|v| *v == 2),
            "oldest half must be dropped"
        );
        assert!(ring.dropped_bytes.load(Ordering::Relaxed) >= (cap / 2) as u64);
    }
}
