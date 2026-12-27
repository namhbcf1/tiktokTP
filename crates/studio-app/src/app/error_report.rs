//! "Báo lỗi" (report error) button: bundles the current error banner plus all
//! recent ERROR/WARN lines from the studio log and MediaSDK logs and POSTs
//! them to the shared Cloudflare worker (`lanstream-logs`) used by all three
//! apps. Upload happens on a background thread; secrets in URL query strings
//! and token/cookie/key fields are redacted before sending.

use super::*;
use crate::updater::winhttp_https_post_json;
use std::sync::Mutex;

const CLOUD_INGEST_URL: &str = "https://lanstream-logs.bangachieu2.workers.dev/api/ingest";
const MAX_EVENTS: usize = 100;
const MAX_MESSAGE_CHARS: usize = 480;
const MAX_BODY_BYTES: usize = 245 * 1024;
const MAX_LOG_TAIL_BYTES: usize = 128 * 1024;

struct ReportStatus {
    message: String,
    ok: Option<bool>,
}

pub(in crate::app) struct ErrorReportUi {
    status: Arc<Mutex<ReportStatus>>,
    inflight: Arc<AtomicBool>,
}

impl ErrorReportUi {
    pub(in crate::app) fn new() -> Self {
        Self {
            status: Arc::new(Mutex::new(ReportStatus {
                message: String::new(),
                ok: None,
            })),
            inflight: Arc::new(AtomicBool::new(false)),
        }
    }

    fn is_busy(&self) -> bool {
        self.inflight.load(Ordering::SeqCst)
    }

    fn snapshot(&self) -> (String, Option<bool>) {
        match self.status.lock() {
            Ok(g) => (g.message.clone(), g.ok),
            Err(p) => {
                let g = p.into_inner();
                (g.message.clone(), g.ok)
            }
        }
    }

    fn set_status(&self, message: String, ok: Option<bool>) {
        if let Ok(mut g) = self.status.lock() {
            g.message = message;
            g.ok = ok;
        }
    }

    fn trigger(
        &self,
        project_root: &Path,
        slot: u8,
        current_error: Option<String>,
        ctx: Option<egui::Context>,
    ) {
        if self.inflight.swap(true, Ordering::SeqCst) {
            return;
        }
        self.set_status("Đang thu thập & gửi báo lỗi...".to_string(), None);
        if let Some(c) = &ctx {
            c.request_repaint();
        }
        let root = project_root.to_path_buf();
        let status = Arc::clone(&self.status);
        let inflight = Arc::clone(&self.inflight);
        let _ = thread::Builder::new()
            .name("tp-error-report".to_string())
            .spawn(move || {
                let result = collect_and_send(&root, slot, current_error.as_deref());
                if let Ok(mut g) = status.lock() {
                    match result {
                        Ok(msg) => {
                            g.message = msg;
                            g.ok = Some(true);
                        }
                        Err(err) => {
                            g.message = format!("Gửi báo lỗi thất bại: {err}");
                            g.ok = Some(false);
                        }
                    }
                }
                inflight.store(false, Ordering::SeqCst);
                if let Some(c) = ctx {
                    c.request_repaint();
                }
            });
    }
}

impl StudioLiteApp {
    pub(in crate::app) fn start_error_report(&mut self, ctx: Option<egui::Context>) {
        let raw = studio_core::bridge_client::active_profile_slot();
        let slot = if (1..=3).contains(&raw) { raw } else { 1 };
        let current = self.error_banner.clone().filter(|s| !s.trim().is_empty());
        self.error_report
            .trigger(&self.project_root, slot, current, ctx);
    }

    pub(in crate::app) fn ui_error_report_button(&mut self, ui: &mut egui::Ui) {
        let busy = self.error_report.is_busy();
        let (message, ok) = self.error_report.snapshot();
        let label = if busy { "Đang gửi..." } else { "Báo lỗi" };
        let btn = egui::Button::new(RichText::new(label).color(TEXT_PRIMARY).size(11.0).strong())
            .fill(BG_ROW_HOVER)
            .stroke(Stroke::new(1.0_f32, BORDER_CONTROL))
            .min_size(Vec2::new(0.0, 22.0));
        let hover = if message.is_empty() {
            "Gửi lỗi hiện tại + toàn bộ dòng ERROR/WARN gần đây (studio-lite + MediaSDK) lên Cloudflare để chẩn đoán. Token/cookie được che."
                .to_string()
        } else {
            format!(
                "{message}\n\nBấm để gửi lại: lỗi hiện tại + ERROR/WARN gần đây (studio-lite + MediaSDK) lên Cloudflare. Token/cookie được che."
            )
        };
        let resp = ui.add_enabled(!busy, btn).on_hover_text(hover);
        if resp.clicked() {
            self.start_error_report(Some(ui.ctx().clone()));
        }
        if !message.is_empty() {
            let col = match ok {
                Some(true) => STATE_EMERALD,
                Some(false) => STATE_RED,
                None => STATE_AMBER,
            };
            let short: String = if message.chars().count() > 44 {
                let mut s: String = message.chars().take(43).collect();
                s.push('…');
                s
            } else {
                message.clone()
            };
            ui.label(RichText::new(short).color(col).size(11.0))
                .on_hover_text(message);
        }
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Redacts query strings (`?a=b...`) and values following token/cookie/secret-like keys.
pub(crate) fn redact_sensitive(input: &str) -> String {
    const KEYS: [&str; 12] = [
        "sessionid",
        "session_id",
        "stream_key",
        "streamkey",
        "signature",
        "password",
        "secret",
        "cookie",
        "token",
        "passwd",
        "auth",
        "sig",
    ];
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let lb = lower.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'?' {
            let mut j = i + 1;
            while j < bytes.len()
                && !bytes[j].is_ascii_whitespace()
                && bytes[j] != b'"'
                && bytes[j] != b'\''
                && bytes[j] != b']'
            {
                j += 1;
            }
            if lower[i + 1..j].contains('=') {
                out.push_str("?<redacted>");
                i = j;
                continue;
            }
        }
        let mut redacted_key = false;
        for key in KEYS {
            if lb[i..].starts_with(key.as_bytes()) {
                let boundary =
                    i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
                if !boundary {
                    continue;
                }
                let mut k = i + key.len();
                while k < bytes.len() && matches!(bytes[k], b' ' | b'_' | b'-') {
                    k += 1;
                }
                if k < bytes.len() && (bytes[k] == b'=' || bytes[k] == b':') {
                    let prev = &input[i..=k];
                    out.push_str(prev);
                    let mut v = k + 1;
                    while v < bytes.len()
                        && !bytes[v].is_ascii_whitespace()
                        && !matches!(bytes[v], b'&' | b';' | b',' | b'"' | b'\'' | b']' | b'}')
                    {
                        v += 1;
                    }
                    if v > k + 1 {
                        out.push_str("***");
                    }
                    i = v;
                    redacted_key = true;
                    break;
                }
            }
        }
        if redacted_key {
            continue;
        }
        let ch = match input[i..].chars().next() {
            Some(c) => c,
            None => break,
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn clip_event_message(line: &str) -> String {
    let redacted = redact_sensitive(line.trim());
    let clipped: String = redacted.chars().take(MAX_MESSAGE_CHARS).collect();
    clipped
}

fn recent_log_files(
    dir: &Path,
    predicate: impl Fn(&str) -> bool,
    max_files: usize,
) -> Vec<PathBuf> {
    let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !predicate(name) {
                continue;
            }
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            files.push((modified, path));
        }
    }
    files.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    files.into_iter().take(max_files).map(|(_, p)| p).collect()
}

/// Reads at most the last `MAX_LOG_TAIL_BYTES` of a log file (lossy UTF-8).
fn read_log_tail(path: &Path) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    let start = bytes.len().saturating_sub(MAX_LOG_TAIL_BYTES);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

fn line_level(line: &str) -> Option<&'static str> {
    if line.contains(" ERROR ") || line.contains(":ERROR:") || line.contains("CRITICAL") {
        Some("ERROR")
    } else if line.contains(" WARN ") || line.contains(":WARN:") || line.contains(" WARNING ") {
        Some("WARN")
    } else {
        None
    }
}

/// Builds the complete Cloudflare ingest JSON (also the unit under test).
pub(crate) fn build_report_json(
    project_root: &Path,
    slot: u8,
    current_error: Option<&str>,
    host: &str,
    now_ms: u64,
) -> (String, usize) {
    let userdata = super::state::userdata_dir(project_root);
    let studio_log_dir = userdata.join("logs").join("Studio-Lite");
    let sdk_log_dir = userdata.join("logs");

    let mut events: Vec<Value> = Vec::new();
    let push_event = |events: &mut Vec<Value>,
                      level: &str,
                      source: &str,
                      event: &str,
                      message: &str,
                      file: Option<&str>| {
        if events.len() >= MAX_EVENTS {
            return;
        }
        let ts = now_ms.saturating_add(events.len() as u64);
        let mut details = serde_json::Map::new();
        if let Some(f) = file {
            details.insert("file".to_string(), Value::String(f.to_string()));
        }
        events.push(json!({
            "ts_ms": ts,
            "level": level,
            "source": source,
            "host_process": "tiktokTP.exe",
            "event": event,
            "message": clip_event_message(message),
            "details": Value::Object(details),
        }));
    };

    if let Some(err) = current_error
        && !err.trim().is_empty()
    {
        push_event(
            &mut events,
            "ERROR",
            "tiktoktp_ui",
            "ErrorBanner",
            err,
            None,
        );
    }

    // Studio diagnostic log: newest 3 files, all ERROR/WARN lines (latest 40 each).
    let studio_files = recent_log_files(&studio_log_dir, |n| n.ends_with(".log"), 3);
    let mut last_trace = String::new();
    for path in &studio_files {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("studio-lite.log")
            .to_string();
        let tail = read_log_tail(path);
        let mut picked: Vec<String> = Vec::new();
        for line in tail.lines() {
            if line.contains("TRACE interval_ms=") {
                last_trace = line.chars().take(400).collect();
            }
            if line_level(line).is_some() {
                picked.push(line.to_string());
            }
        }
        for line in picked.iter().rev().take(40).rev() {
            let level = line_level(line).unwrap_or("ERROR");
            push_event(
                &mut events,
                level,
                "tiktoktp_studio_log",
                "StudioLogLine",
                line,
                Some(&name),
            );
        }
    }

    // MediaSDK logs: newest 3 files (server_sdkv2 / server / client), ERROR/FATAL lines.
    let sdk_files = recent_log_files(
        &sdk_log_dir,
        |n| {
            (n.ends_with("-server_sdkv2.txt")
                || n.ends_with("-server.txt")
                || n.ends_with("-client.txt"))
                && !n.contains(".log")
        },
        3,
    );
    for path in &sdk_files {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("sdk-log")
            .to_string();
        let tail = read_log_tail(path);
        let mut picked: Vec<String> = Vec::new();
        for line in tail.lines() {
            let is_err = line.contains("ERROR") || line.contains("FATAL");
            if is_err {
                picked.push(line.to_string());
            }
        }
        for line in picked.iter().rev().take(30).rev() {
            let level = if line.contains("FATAL") {
                "CRITICAL"
            } else {
                "ERROR"
            };
            push_event(
                &mut events,
                level,
                "tiktoktp_mediasdk_log",
                "MediaSdkLogLine",
                line,
                Some(&name),
            );
        }
    }

    let staged_marker = project_root.join(".runtime/.staged_source.json");
    let staged_version = std::fs::read_to_string(&staged_marker)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| {
            v.get("version")
                .and_then(|x| x.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "none".to_string());
    let engine_ready = project_root
        .join(".runtime/resources/app/bridge.js")
        .is_file();
    let exe_path = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();

    let status = json!({
        "slot": slot,
        "app_version": env!("CARGO_PKG_VERSION"),
        "exe_path": exe_path,
        "project_root": project_root.display().to_string(),
        "userdata_dir": userdata.display().to_string(),
        "engine_staged_version": staged_version,
        "engine_ready": engine_ready,
        "has_error_banner": current_error.is_some_and(|s| !s.trim().is_empty()),
        "studio_log_files_scanned": studio_files.len(),
        "sdk_log_files_scanned": sdk_files.len(),
        "last_trace": clip_event_message(&last_trace),
        "client": "tiktokTP Error Report",
    });

    let mut report_events = std::mem::take(&mut events);
    loop {
        let body = json!({
            "host": host,
            "role": "tiktokTP",
            "app_version": env!("CARGO_PKG_VERSION"),
            "status": status,
            "events": report_events,
        })
        .to_string();
        if body.len() <= MAX_BODY_BYTES || report_events.len() <= 1 {
            let count = report_events.len();
            return (body, count);
        }
        // Drop the oldest extra events first, keeping the newest ones and the banner.
        if report_events.len() > 2 {
            report_events.remove(1);
        } else {
            report_events.pop();
        }
    }
}

fn collect_and_send(
    project_root: &Path,
    slot: u8,
    current_error: Option<&str>,
) -> Result<String, String> {
    let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "unknown-host".to_string());
    let (body, count) = build_report_json(project_root, slot, current_error, &host, unix_ms());
    let (status, response) = winhttp_https_post_json(CLOUD_INGEST_URL, &body, 12_000)?;
    if status == 200 && response.contains("\"ok\":true") {
        return Ok(format!(
            "Đã gửi báo lỗi lên Cloudflare ({count} sự kiện, HTTP 200)."
        ));
    }
    let snippet: String = response.chars().take(140).collect();
    Err(format!("Cloudflare trả về HTTP {status}: {snippet}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_query_strings_and_token_fields() {
        let line = "rtmp://push.example/live/abc?token=SECRET&expire=123 pushed ok";
        let out = redact_sensitive(line);
        assert!(out.starts_with("rtmp://push.example/live/abc?<redacted>"));
        assert!(!out.contains("SECRET"));
        let line2 = "GET /x?stream_key=abcdef123 sessionid=zzz cookie=qq normal=1";
        let out2 = redact_sensitive(line2);
        assert!(!out2.contains("abcdef123"));
        assert!(!out2.contains("zzz"));
        assert!(!out2.contains("qq"));
        assert!(out2.contains("normal=1"));
    }

    #[test]
    #[ignore = "gửi thật lên Cloudflare (cần mạng)"]
    fn live_send_error_report_to_cloudflare() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let res = collect_and_send(
            &root,
            1,
            Some("tiktokTP build self-test: báo lỗi thử (không phải lỗi thật)"),
        );
        assert!(res.is_ok(), "{res:?}");
        println!("{}", res.unwrap());
    }

    #[test]
    fn builds_report_from_studio_and_sdk_logs() {
        let dir = std::env::temp_dir().join(format!(
            "tiktoktp-report-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let studio = dir.join(".userdata/logs/Studio-Lite");
        std::fs::create_dir_all(&studio).unwrap();
        std::fs::write(
            studio.join("studio-lite.log"),
            "2026-12-27T15:50:54Z START tiktokTP\n2026-12-27T15:51:00Z ERROR bridge/start failed actions.rs:330\n2026-12-27T15:51:01Z WARN slow rpc\n2026-12-27T15:51:02Z TRACE interval_ms=10000 frames_processed=580\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(".userdata/logs/2026-12-27T15-50-57-218Z-server_sdkv2.txt"),
            "[pid[1]tid[2]2026-12-27/22:50:58.436:ERROR:dshow_visual_source.cc(797)] ParseDShowRunError Catch exception\n[pid[1]tid[2]2026-12-27/22:50:58.500:INFO:ok.cc(1)] fine\n",
        )
        .unwrap();
        let (body, count) = build_report_json(
            &dir,
            1,
            Some("Không vào được kênh voice — token=abc"),
            "TEST-HOST",
            1_700_000_000_000,
        );
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["host"], "TEST-HOST");
        assert_eq!(v["role"], "tiktokTP");
        assert_eq!(count, 4, "banner + 2 studio lines + 1 sdk error");
        let events = v["events"].as_array().unwrap();
        assert_eq!(events.len(), 4);
        assert_eq!(events[0]["event"], "ErrorBanner");
        assert!(!events[0]["message"].as_str().unwrap().contains("abc"));
        assert!(events.iter().any(|e| e["source"] == "tiktoktp_studio_log"));
        assert!(
            events
                .iter()
                .any(|e| e["source"] == "tiktoktp_mediasdk_log")
        );
        assert!(
            v["status"]["last_trace"]
                .as_str()
                .unwrap()
                .contains("TRACE interval_ms")
        );
        assert!(body.len() < MAX_BODY_BYTES);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
