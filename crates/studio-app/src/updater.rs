//! In-app Windows updater for `tiktokTP` (`namhbcf1/tiktokTP`).
//!
//! The update flow never touches the user's runtime, profiles or bridge data:
//!
//! 1. `check_github_update` downloads `latest.json` from the latest GitHub release
//!    (with the GitHub Releases API as a fallback) and compares semver with
//!    [`APP_VERSION`].
//! 2. The new `tiktokTP.exe` is downloaded to
//!    `%LOCALAPPDATA%\tiktokTP\update\pending.exe` and verified (minimum size,
//!    `MZ` header, exact byte size and SHA-256).
//! 3. [`apply_pending_update`] writes an apply plan and starts `pending.exe` with
//!    the hidden `--apply-update=<plan>` helper entry point. The helper waits for
//!    this process to exit, replaces the running executable (direct atomic
//!    replace, or rename the running executable to `.old` first when another
//!    P1/P2/P3 instance still locks it), then relaunches it with the same CLI
//!    arguments.
//!
//! Only Windows is supported for installing updates; the manifest/semver/hash
//! parsing is platform independent so it can be unit tested everywhere.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering as CmpOrdering;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Version compiled into the application (`workspace.package.version`).
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Public repository that hosts our releases.
pub const GITHUB_REPO: &str = "namhbcf1/tiktokTP";
/// Versioned manifest published next to `tiktokTP.exe` on every release.
pub const LATEST_JSON_URL: &str =
    "https://github.com/namhbcf1/tiktokTP/releases/latest/download/latest.json";
/// Optional fallback when the manifest is unavailable.
pub const GITHUB_LATEST_API_URL: &str =
    "https://api.github.com/repos/namhbcf1/tiktokTP/releases/latest";
/// A downloaded `tiktokTP.exe` smaller than this is treated as a broken payload.
const MIN_UPDATE_BYTES: u64 = 65_536;
const MAX_NOTES_CHARS: usize = 1_500;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub download_url: String,
    pub sha256: Option<String>,
    pub size_bytes: Option<u64>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate(String),
    Available(ReleaseInfo),
    Offline(String),
}

// ---------------------------------------------------------------------------
// SHA-256 (RFC 6234), pure safe Rust so no extra crate is needed.
// ---------------------------------------------------------------------------

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    #[allow(clippy::needless_range_loop)]
    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            let off = i * 4;
            w[i] = u32::from_be_bytes([block[off], block[off + 1], block[off + 2], block[off + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(data.len() as u64);

        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }

        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &block);
            data = &data[64..];
        }

        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = (self.total_bytes as u128).wrapping_mul(8) as u64;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;

        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }

        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);

        let mut hex = String::with_capacity(64);
        for word in self.state {
            for byte in word.to_be_bytes() {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{byte:02x}");
            }
        }
        hex
    }
}

#[cfg(test)]
pub fn sha256_bytes_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize_hex()
}

pub fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| {
        format!(
            "Không mở được tệp để kiểm tra SHA-256 ({}): {e}",
            path.display()
        )
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Lỗi đọc tệp kiểm tra SHA-256: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

// ---------------------------------------------------------------------------
// Semver parsing/comparison.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreId {
    Num(u64),
    Alpha(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Semver {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<Vec<PreId>>,
}

fn parse_semver(raw: &str) -> Option<Semver> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let without_build = trimmed.split('+').next()?.trim();
    if without_build.is_empty() {
        return None;
    }

    let (core_str, pre_str) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };

    let mut nums = core_str.split('.');
    let major: u64 = nums.next()?.parse().ok()?;
    let minor: u64 = nums.next().unwrap_or("0").parse().ok()?;
    let patch: u64 = nums.next().unwrap_or("0").parse().ok()?;
    if nums.next().is_some() {
        return None;
    }

    let pre = match pre_str {
        Some(p) => {
            if p.is_empty() {
                return None;
            }
            let mut ids = Vec::new();
            for part in p.split('.') {
                if part.is_empty() {
                    return None;
                }
                if part.chars().all(|c| c.is_ascii_digit()) {
                    ids.push(PreId::Num(part.parse().ok()?));
                } else {
                    ids.push(PreId::Alpha(part.to_ascii_lowercase()));
                }
            }
            Some(ids)
        }
        None => None,
    };

    Some(Semver {
        major,
        minor,
        patch,
        pre,
    })
}

fn compare_pre_ids(a: &[PreId], b: &[PreId]) -> CmpOrdering {
    for (x, y) in a.iter().zip(b.iter()) {
        let ord = match (x, y) {
            (PreId::Num(nx), PreId::Num(ny)) => nx.cmp(ny),
            (PreId::Num(_), PreId::Alpha(_)) => CmpOrdering::Less,
            (PreId::Alpha(_), PreId::Num(_)) => CmpOrdering::Greater,
            (PreId::Alpha(ax), PreId::Alpha(ay)) => ax.cmp(ay),
        };
        if ord != CmpOrdering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

/// `true` when `candidate` is a semantic version newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(cand)) = (parse_semver(current), parse_semver(candidate)) else {
        return false;
    };
    let core_ord = (cand.major, cand.minor, cand.patch).cmp(&(cur.major, cur.minor, cur.patch));
    if core_ord != CmpOrdering::Equal {
        return core_ord == CmpOrdering::Greater;
    }
    match (&cur.pre, &cand.pre) {
        (None, None) => false,
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (Some(a), Some(b)) => compare_pre_ids(b, a) == CmpOrdering::Greater,
    }
}

fn normalize_sha256_hex(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let stripped = if s.len() >= 7 && s[..7].eq_ignore_ascii_case("sha256:") {
        s[7..].trim()
    } else {
        s
    };
    if stripped.len() != 64 || !stripped.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Định dạng sha256 trong metadata phát hành không hợp lệ.".to_owned());
    }
    Ok(Some(stripped.to_ascii_lowercase()))
}

fn validate_sha256_hex(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Mã SHA-256 của bản cập nhật không hợp lệ.".to_owned());
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn clamp_notes(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut notes: String = trimmed.chars().take(MAX_NOTES_CHARS).collect();
    if trimmed.chars().count() > MAX_NOTES_CHARS {
        notes.push('…');
    }
    Some(notes)
}

/// Parses the release manifest served as `latest.json`.
///
/// `sha256` and `size` are mandatory for the primary manifest: the updater
/// refuses to install an executable it cannot verify against the published hash.
pub fn parse_latest_json(json: &str) -> Result<ReleaseInfo, String> {
    let val: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("latest.json không hợp lệ: {e}"))?;
    let raw_ver = val
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let version = raw_ver.trim_start_matches(['v', 'V']).to_owned();
    if version.is_empty() || parse_semver(&version).is_none() {
        return Err("latest.json thiếu trường version hợp lệ.".to_owned());
    }

    let tag = val
        .get("tag")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("v{version}"));

    let download_url = val
        .get("url")
        .or_else(|| val.get("download_url"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    if download_url.is_empty() {
        return Err("latest.json thiếu URL tải xuống.".to_owned());
    }
    parse_http_url(&download_url)?;

    let sha256 = normalize_sha256_hex(val.get("sha256").and_then(|v| v.as_str()))?
        .ok_or_else(|| "latest.json thiếu sha256 của tệp cập nhật.".to_owned())?;
    let size_bytes = val
        .get("size")
        .and_then(|v| v.as_u64())
        .filter(|s| *s > 0)
        .ok_or_else(|| "latest.json thiếu kích thước tệp (size) hợp lệ.".to_owned())?;
    let notes = val
        .get("notes")
        .and_then(|v| v.as_str())
        .and_then(clamp_notes);

    Ok(ReleaseInfo {
        version,
        tag,
        download_url,
        sha256: Some(sha256),
        size_bytes: Some(size_bytes),
        notes,
    })
}

/// Fallback parser for `GET /repos/namhbcf1/tiktokTP/releases/latest`.
///
/// The raw `tiktokTP.exe` asset is preferred. Its GitHub `digest` is required so
/// the fallback path keeps the same SHA-256 guarantee as `latest.json`.
pub fn parse_github_release_api_json(json: &str) -> Result<ReleaseInfo, String> {
    let val: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("Phản hồi GitHub API không hợp lệ: {e}"))?;
    if val.get("draft").and_then(|v| v.as_bool()) == Some(true) {
        return Err("Bản phát hành đang ở trạng thái nháp.".to_owned());
    }

    let raw_tag = val
        .get("tag_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let version = raw_tag.trim_start_matches(['v', 'V']).to_owned();
    if version.is_empty() || parse_semver(&version).is_none() {
        return Err("GitHub release thiếu tag_name hợp lệ.".to_owned());
    }
    let tag = if raw_tag.is_empty() {
        format!("v{version}")
    } else {
        raw_tag.to_owned()
    };

    let assets = val
        .get("assets")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "GitHub release không có danh sách tệp tải.".to_owned())?;

    let mut chosen: Option<(i32, String, Option<u64>, String)> = None;
    for asset in assets {
        let name = asset.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let url = asset
            .get("browser_download_url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if url.is_empty() || parse_http_url(url).is_err() {
            continue;
        }
        let low_name = name.to_ascii_lowercase();
        let score = if low_name == "tiktoktp.exe" {
            10
        } else if low_name.ends_with(".exe") && low_name.contains("tiktoktp") {
            5
        } else if low_name.ends_with(".exe") {
            1
        } else {
            continue;
        };
        let Some(sha256) = normalize_sha256_hex(asset.get("digest").and_then(|v| v.as_str()))?
        else {
            continue;
        };
        let size_bytes = asset.get("size").and_then(|v| v.as_u64());

        if chosen.as_ref().map(|c| score > c.0).unwrap_or(true) {
            chosen = Some((score, url.to_owned(), size_bytes, sha256));
        }
    }

    let (_, download_url, size_bytes, sha256) = chosen
        .ok_or_else(|| "GitHub release chưa có tệp tiktokTP.exe kèm digest SHA-256.".to_owned())?;
    let notes = val
        .get("body")
        .and_then(|v| v.as_str())
        .and_then(clamp_notes);

    Ok(ReleaseInfo {
        version,
        tag,
        download_url,
        sha256: Some(sha256),
        size_bytes,
        notes,
    })
}

// ---------------------------------------------------------------------------
// URL validation + WinHTTP transport.
// ---------------------------------------------------------------------------

/// Lightweight URL check: HTTPS for remote hosts, plain HTTP only for loopback
/// (used by unit tests). Returns `(is_https, host, port, path)`.
pub fn parse_http_url(url: &str) -> Result<(bool, String, u16, String), String> {
    let trimmed = url.trim();
    let (is_https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return Err("URL cập nhật phải bắt đầu bằng https://".to_owned());
    };

    if rest.is_empty() || rest.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("URL cập nhật không hợp lệ.".to_owned());
    }

    let no_frag = rest.split('#').next().unwrap_or(rest);
    let split_idx = match (no_frag.find('/'), no_frag.find('?')) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => no_frag.len(),
    };

    let authority = &no_frag[..split_idx];
    let raw_path = &no_frag[split_idx..];
    if authority.is_empty() || authority.contains('@') {
        return Err("Tên miền trong URL cập nhật không hợp lệ.".to_owned());
    }

    let (host, port) = if let Some((h, p_str)) = authority.rsplit_once(':') {
        if h.is_empty() || h.contains(':') {
            return Err("Máy chủ trong URL cập nhật không hợp lệ.".to_owned());
        }
        let port: u16 = p_str
            .parse()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| "Cổng trong URL cập nhật không hợp lệ.".to_owned())?;
        (h.to_owned(), port)
    } else {
        (authority.to_owned(), if is_https { 443 } else { 80 })
    };

    if !is_https && host != "127.0.0.1" {
        return Err("Từ chối kết nối HTTP không mã hóa tới máy chủ ngoài.".to_owned());
    }

    let path = if raw_path.is_empty() {
        "/".to_owned()
    } else if raw_path.starts_with('?') {
        format!("/{raw_path}")
    } else {
        raw_path.to_owned()
    };

    Ok((is_https, host, port, path))
}

#[cfg(windows)]
#[allow(non_snake_case)]
mod winhttp {
    use std::ffi::c_void;
    use std::io::Write as _;
    use std::mem::size_of;
    use std::path::Path;
    use std::ptr::{null, null_mut};

    #[link(name = "winhttp")]
    unsafe extern "system" {
        fn WinHttpOpen(
            pszAgentW: *const u16,
            dwAccessType: u32,
            pszProxyW: *const u16,
            pszProxyBypassW: *const u16,
            dwFlags: u32,
        ) -> *mut c_void;
        fn WinHttpSetTimeouts(
            hInternet: *mut c_void,
            nResolveTimeout: i32,
            nConnectTimeout: i32,
            nSendTimeout: i32,
            nReceiveTimeout: i32,
        ) -> i32;
        fn WinHttpConnect(
            hSession: *mut c_void,
            pswzServerName: *const u16,
            nServerPort: u16,
            dwReserved: u32,
        ) -> *mut c_void;
        fn WinHttpOpenRequest(
            hConnect: *mut c_void,
            pwszVerb: *const u16,
            pwszObjectName: *const u16,
            pwszVersion: *const u16,
            pwszReferrer: *const u16,
            ppwszAcceptTypes: *const *const u16,
            dwFlags: u32,
        ) -> *mut c_void;
        fn WinHttpSetOption(
            hInternet: *mut c_void,
            dwOption: u32,
            lpBuffer: *const c_void,
            dwBufferLength: u32,
        ) -> i32;
        fn WinHttpSendRequest(
            hRequest: *mut c_void,
            lpszHeaders: *const u16,
            dwHeadersLength: u32,
            lpOptional: *const c_void,
            dwOptionalLength: u32,
            dwTotalLength: u32,
            dwContext: usize,
        ) -> i32;
        fn WinHttpReceiveResponse(hRequest: *mut c_void, lpReserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(
            hRequest: *mut c_void,
            dwInfoLevel: u32,
            pwszName: *const u16,
            lpBuffer: *mut c_void,
            lpdwBufferLength: *mut u32,
            lpdwIndex: *mut u32,
        ) -> i32;
        fn WinHttpQueryDataAvailable(
            hRequest: *mut c_void,
            lpdwNumberOfBytesAvailable: *mut u32,
        ) -> i32;
        fn WinHttpReadData(
            hRequest: *mut c_void,
            lpBuffer: *mut c_void,
            dwNumberOfBytesToRead: u32,
            lpdwNumberOfBytesRead: *mut u32,
        ) -> i32;
        fn WinHttpCloseHandle(hInternet: *mut c_void) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLastError() -> u32;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn from_wide_fixed(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end]).trim().to_owned()
    }

    struct WinHttpHandle(*mut c_void);

    impl Drop for WinHttpHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a non-null WinHTTP handle created by WinHttpOpen/Connect/OpenRequest.
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    struct WinHttpResponse {
        req: WinHttpHandle,
        _conn: WinHttpHandle,
        _session: WinHttpHandle,
        status: u16,
    }

    fn winhttp_open_get(
        url: &str,
        accept_json: bool,
        timeout_ms: i32,
    ) -> Result<WinHttpResponse, String> {
        let (is_https, host, port, path) = super::parse_http_url(url)?;

        // SAFETY: all pointers below are valid for the duration of the WinHTTP call;
        // handles are owned by `WinHttpHandle` and closed on drop.
        unsafe {
            let agent = to_wide("tiktokTP-Updater/1.0");
            let mut h_session_raw = WinHttpOpen(agent.as_ptr(), 4, null(), null(), 0);
            if h_session_raw.is_null() {
                h_session_raw = WinHttpOpen(agent.as_ptr(), 0, null(), null(), 0);
            }
            if h_session_raw.is_null() {
                return Err(format!("WinHttpOpen thất bại ({})", GetLastError()));
            }
            let session = WinHttpHandle(h_session_raw);
            WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);

            let host_w = to_wide(&host);
            let h_conn_raw = WinHttpConnect(session.0, host_w.as_ptr(), port, 0);
            if h_conn_raw.is_null() {
                return Err(format!("WinHttpConnect thất bại ({})", GetLastError()));
            }
            let conn = WinHttpHandle(h_conn_raw);

            let verb_w = to_wide("GET");
            let path_w = to_wide(&path);
            let flags = if is_https { 0x0080_0000 } else { 0 };
            let h_req_raw = WinHttpOpenRequest(
                conn.0,
                verb_w.as_ptr(),
                path_w.as_ptr(),
                null(),
                null(),
                null(),
                flags,
            );
            if h_req_raw.is_null() {
                return Err(format!("WinHttpOpenRequest thất bại ({})", GetLastError()));
            }
            let req = WinHttpHandle(h_req_raw);

            if is_https {
                let policy: u32 = 2; // disallow HTTPS -> HTTP redirects downgrade
                WinHttpSetOption(
                    req.0,
                    88,
                    &policy as *const u32 as *const c_void,
                    size_of::<u32>() as u32,
                );
            }

            let hdrs_w = if accept_json {
                Some(to_wide("Accept: application/json\r\n"))
            } else {
                None
            };
            let sent = WinHttpSendRequest(
                req.0,
                hdrs_w.as_ref().map(|v| v.as_ptr()).unwrap_or(null()),
                hdrs_w.as_ref().map(|_| u32::MAX).unwrap_or(0),
                null(),
                0,
                0,
                0,
            );
            if sent == 0 || WinHttpReceiveResponse(req.0, null_mut()) == 0 {
                return Err(format!(
                    "Không kết nối được tới máy chủ ({})",
                    GetLastError()
                ));
            }

            let mut status: u32 = 0;
            let mut status_len = size_of::<u32>() as u32;
            WinHttpQueryHeaders(
                req.0,
                19 | 0x2000_0000,
                null(),
                &mut status as *mut u32 as *mut c_void,
                &mut status_len,
                null_mut(),
            );

            Ok(WinHttpResponse {
                req,
                _conn: conn,
                _session: session,
                status: status as u16,
            })
        }
    }

    pub fn https_get(url: &str, timeout_ms: i32) -> Result<(u16, String), String> {
        const MAX_JSON_BYTES: usize = 256 * 1024;
        let resp = winhttp_open_get(url, true, timeout_ms)?;

        // SAFETY: `resp.req` is a live WinHTTP request handle; `chunk` is a valid
        // writable buffer of `to_read` bytes for each WinHttpReadData call.
        unsafe {
            let mut body_out = Vec::new();
            while body_out.len() < MAX_JSON_BYTES {
                let mut avail: u32 = 0;
                if WinHttpQueryDataAvailable(resp.req.0, &mut avail) == 0 {
                    return Err(format!("Lỗi đọc dữ liệu phản hồi ({})", GetLastError()));
                }
                if avail == 0 {
                    break;
                }
                let remaining = MAX_JSON_BYTES - body_out.len();
                let to_read = (avail as usize).min(remaining).min(64 * 1024) as u32;
                let mut chunk = vec![0u8; to_read as usize];
                let mut read_n: u32 = 0;
                if WinHttpReadData(
                    resp.req.0,
                    chunk.as_mut_ptr() as *mut c_void,
                    to_read,
                    &mut read_n,
                ) == 0
                {
                    return Err(format!("WinHttpReadData thất bại ({})", GetLastError()));
                }
                if read_n == 0 {
                    break;
                }
                body_out.extend_from_slice(&chunk[..read_n as usize]);
            }

            Ok((resp.status, String::from_utf8_lossy(&body_out).into_owned()))
        }
    }

    /// POSTs a UTF-8 JSON body (max 256 KiB) to an HTTPS URL via WinHTTP and
    /// returns (status, response body). Used by the Cloudflare error report.
    pub fn https_post_json(
        url: &str,
        body: &str,
        timeout_ms: i32,
    ) -> Result<(u16, String), String> {
        const MAX_BODY_BYTES: usize = 256 * 1024;
        const MAX_RESPONSE_BYTES: usize = 32 * 1024;
        let body_bytes = body.as_bytes();
        if body_bytes.len() > MAX_BODY_BYTES {
            return Err(format!(
                "Gói báo lỗi quá lớn ({} bytes > {} bytes).",
                body_bytes.len(),
                MAX_BODY_BYTES
            ));
        }
        let (is_https, host, port, path) = super::parse_http_url(url)?;

        // SAFETY: every pointer below is valid for the duration of the WinHTTP
        // call; handles are owned by WinHttpHandle and closed on drop.
        unsafe {
            let agent = to_wide("tiktokTP-ErrorReport/1.0");
            let mut h_session_raw = WinHttpOpen(agent.as_ptr(), 4, null(), null(), 0);
            if h_session_raw.is_null() {
                h_session_raw = WinHttpOpen(agent.as_ptr(), 0, null(), null(), 0);
            }
            if h_session_raw.is_null() {
                return Err(format!("WinHttpOpen thất bại ({})", GetLastError()));
            }
            let session = WinHttpHandle(h_session_raw);
            WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);

            let host_w = to_wide(&host);
            let h_conn_raw = WinHttpConnect(session.0, host_w.as_ptr(), port, 0);
            if h_conn_raw.is_null() {
                return Err(format!("WinHttpConnect thất bại ({})", GetLastError()));
            }
            let conn = WinHttpHandle(h_conn_raw);

            let verb_w = to_wide("POST");
            let path_w = to_wide(&path);
            let flags = if is_https { 0x0080_0000 } else { 0 };
            let h_req_raw = WinHttpOpenRequest(
                conn.0,
                verb_w.as_ptr(),
                path_w.as_ptr(),
                null(),
                null(),
                null(),
                flags,
            );
            if h_req_raw.is_null() {
                return Err(format!("WinHttpOpenRequest thất bại ({})", GetLastError()));
            }
            let req = WinHttpHandle(h_req_raw);
            if is_https {
                let policy: u32 = 2; // disallow HTTPS -> HTTP redirects
                WinHttpSetOption(
                    req.0,
                    88,
                    &policy as *const u32 as *const c_void,
                    size_of::<u32>() as u32,
                );
            }

            let hdrs_w = to_wide(
                "Content-Type: application/json; charset=utf-8\r\nAccept: application/json\r\n",
            );
            let sent = WinHttpSendRequest(
                req.0,
                hdrs_w.as_ptr(),
                u32::MAX,
                body_bytes.as_ptr() as *const c_void,
                body_bytes.len() as u32,
                body_bytes.len() as u32,
                0,
            );
            if sent == 0 || WinHttpReceiveResponse(req.0, null_mut()) == 0 {
                return Err(format!(
                    "Không kết nối được tới Cloudflare ({})",
                    GetLastError()
                ));
            }

            let mut status: u32 = 0;
            let mut status_len = size_of::<u32>() as u32;
            WinHttpQueryHeaders(
                req.0,
                19 | 0x2000_0000,
                null(),
                &mut status as *mut u32 as *mut c_void,
                &mut status_len,
                null_mut(),
            );

            let mut body_out: Vec<u8> = Vec::new();
            loop {
                let mut avail: u32 = 0;
                if WinHttpQueryDataAvailable(req.0, &mut avail) == 0 || avail == 0 {
                    break;
                }
                let to_read = avail.min(8192) as usize;
                let mut buf = vec![0u8; to_read];
                let mut read_n: u32 = 0;
                if WinHttpReadData(
                    req.0,
                    buf.as_mut_ptr() as *mut c_void,
                    to_read as u32,
                    &mut read_n,
                ) == 0
                    || read_n == 0
                {
                    break;
                }
                body_out.extend_from_slice(&buf[..read_n as usize]);
                if body_out.len() >= MAX_RESPONSE_BYTES {
                    break;
                }
            }

            Ok((
                status as u16,
                String::from_utf8_lossy(&body_out).into_owned(),
            ))
        }
    }

    pub fn download_to_file(
        url: &str,
        dest: &Path,
        timeout_ms: i32,
        on_progress: &dyn Fn(u64, Option<u64>),
    ) -> Result<u64, String> {
        const CHUNK_BYTES: usize = 64 * 1024;
        let resp = winhttp_open_get(url, false, timeout_ms)?;
        if resp.status != 200 {
            return Err(format!(
                "Máy chủ trả về HTTP {} khi tải bản cập nhật.",
                resp.status
            ));
        }

        // SAFETY: handles in `resp` are live; all buffers passed to WinHTTP are
        // valid for the requested lengths; `file` is owned by this function.
        unsafe {
            let mut cl_buf = [0u16; 64];
            let mut cl_len = (cl_buf.len() * size_of::<u16>()) as u32;
            let total_bytes = if WinHttpQueryHeaders(
                resp.req.0,
                5, // WINHTTP_QUERY_CONTENT_LENGTH
                null(),
                cl_buf.as_mut_ptr() as *mut c_void,
                &mut cl_len,
                null_mut(),
            ) != 0
            {
                from_wide_fixed(&cl_buf).parse::<u64>().ok()
            } else {
                None
            };

            if let Some(parent) = dest.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Không tạo được thư mục tạm: {e}"))?;
            }

            let part_path = dest.with_extension("part");
            let mut file = std::fs::File::create(&part_path)
                .map_err(|e| format!("Không tạo được tệp tạm {}: {e}", part_path.display()))?;

            let mut downloaded: u64 = 0;
            let mut buf = vec![0u8; CHUNK_BYTES];
            on_progress(0, total_bytes);

            let stream_res: Result<(), String> = (|| {
                loop {
                    let mut avail: u32 = 0;
                    if WinHttpQueryDataAvailable(resp.req.0, &mut avail) == 0 {
                        return Err(format!("Mất kết nối khi tải xuống ({})", GetLastError()));
                    }
                    if avail == 0 {
                        break;
                    }
                    let mut remaining_avail = avail as usize;
                    while remaining_avail > 0 {
                        let to_read = remaining_avail.min(CHUNK_BYTES) as u32;
                        let mut read_n: u32 = 0;
                        if WinHttpReadData(
                            resp.req.0,
                            buf.as_mut_ptr() as *mut c_void,
                            to_read,
                            &mut read_n,
                        ) == 0
                        {
                            return Err(format!("Lỗi đọc dữ liệu tải xuống ({})", GetLastError()));
                        }
                        if read_n == 0 {
                            break;
                        }
                        let n = read_n as usize;
                        file.write_all(&buf[..n])
                            .map_err(|e| format!("Lỗi ghi tệp tải xuống: {e}"))?;
                        downloaded += n as u64;
                        remaining_avail = remaining_avail.saturating_sub(n);
                        on_progress(downloaded, total_bytes);
                    }
                }
                file.flush()
                    .map_err(|e| format!("Lỗi lưu bộ đệm tệp tải xuống: {e}"))?;
                Ok(())
            })();

            drop(file);

            if let Err(err) = stream_res {
                let _ = std::fs::remove_file(&part_path);
                return Err(err);
            }

            if let Some(expected_len) = total_bytes
                && downloaded != expected_len
            {
                let _ = std::fs::remove_file(&part_path);
                return Err(format!(
                    "Tải xuống bị thiếu dữ liệu ({downloaded}/{expected_len} bytes)."
                ));
            }

            std::fs::rename(&part_path, dest).map_err(|e| {
                let _ = std::fs::remove_file(&part_path);
                format!("Không đổi tên được tệp cập nhật tạm: {e}")
            })?;

            Ok(downloaded)
        }
    }
}

#[cfg(windows)]
pub fn winhttp_https_get(url: &str, timeout_ms: i32) -> Result<(u16, String), String> {
    winhttp::https_get(url, timeout_ms)
}

#[cfg(windows)]
pub fn winhttp_https_post_json(
    url: &str,
    body: &str,
    timeout_ms: i32,
) -> Result<(u16, String), String> {
    winhttp::https_post_json(url, body, timeout_ms)
}

#[cfg(not(windows))]
pub fn winhttp_https_post_json(
    _url: &str,
    _body: &str,
    _timeout_ms: i32,
) -> Result<(u16, String), String> {
    Err("Báo lỗi Cloudflare chỉ hỗ trợ Windows.".to_string())
}

#[cfg(windows)]
pub fn winhttp_download_to_file(
    url: &str,
    dest: &Path,
    timeout_ms: i32,
    on_progress: &dyn Fn(u64, Option<u64>),
) -> Result<u64, String> {
    winhttp::download_to_file(url, dest, timeout_ms, on_progress)
}

/// Checks GitHub for a newer release. Never panics or blocks UI threads: callers
/// run it on a worker thread. Network errors are reported as [`UpdateCheckOutcome::Offline`].
pub fn check_github_update() -> UpdateCheckOutcome {
    #[cfg(windows)]
    {
        let primary_res = match winhttp_https_get(LATEST_JSON_URL, 3500) {
            Ok((200, body)) => parse_latest_json(&body),
            Ok((status, _)) => Err(format!("latest.json trả về HTTP {status}")),
            Err(e) => Err(e),
        };

        let info = match primary_res {
            Ok(info) => info,
            Err(primary_err) => match winhttp_https_get(GITHUB_LATEST_API_URL, 4000) {
                Ok((200, body)) => match parse_github_release_api_json(&body) {
                    Ok(info) => info,
                    Err(api_err) => {
                        return UpdateCheckOutcome::Offline(format!("{primary_err}; {api_err}"));
                    }
                },
                Ok((status, _)) => {
                    return UpdateCheckOutcome::Offline(format!(
                        "latest.json: {primary_err}; GitHub API trả về HTTP {status}"
                    ));
                }
                Err(api_err) => {
                    return UpdateCheckOutcome::Offline(format!("{primary_err}; {api_err}"));
                }
            },
        };

        if is_newer_version(APP_VERSION, &info.version) {
            UpdateCheckOutcome::Available(info)
        } else {
            UpdateCheckOutcome::UpToDate(info.version)
        }
    }
    #[cfg(not(windows))]
    {
        UpdateCheckOutcome::Offline("Tự động cập nhật chỉ hỗ trợ Windows.".to_owned())
    }
}

// ---------------------------------------------------------------------------
// Download + verification into `%LOCALAPPDATA%\tiktokTP\update\pending.exe`.
// ---------------------------------------------------------------------------

/// Folder that holds update downloads, the apply plan and the helper log.
pub fn update_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("tiktokTP").join("update")
}

pub fn pending_update_path() -> PathBuf {
    update_dir().join("pending.exe")
}

/// Appends a line to `%LOCALAPPDATA%\tiktokTP\update\update.log` (best effort).
pub fn log_update(message: &str) {
    let dir = update_dir();
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("update.log"))
    {
        let _ = writeln!(file, "[{stamp}] {message}");
    }
}

fn has_mz_header(path: &Path) -> bool {
    let mut header = [0u8; 2];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok()
        && &header == b"MZ"
}

#[cfg(windows)]
fn download_via_http(
    url: &str,
    dest: &Path,
    on_progress: &dyn Fn(u64, Option<u64>),
) -> Result<u64, String> {
    winhttp_download_to_file(url, dest, 30_000, on_progress)
}

#[cfg(not(windows))]
fn download_via_http(
    _url: &str,
    _dest: &Path,
    _on_progress: &dyn Fn(u64, Option<u64>),
) -> Result<u64, String> {
    Err("Tự động cập nhật chỉ hỗ trợ Windows.".to_owned())
}

fn download_and_verify_to(
    info: &ReleaseInfo,
    dest: &Path,
    min_size_bytes: u64,
    on_progress: &dyn Fn(u64, Option<u64>),
) -> Result<PathBuf, String> {
    let expected_sha = validate_sha256_hex(
        info.sha256
            .as_deref()
            .ok_or_else(|| "Bản cập nhật thiếu mã SHA-256; từ chối cài đặt.".to_owned())?,
    )?;
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("Không tạo được thư mục cập nhật: {e}"))?;
    }
    let _ = fs::remove_file(dest);

    let downloaded = download_via_http(&info.download_url, dest, on_progress)?;

    if downloaded < min_size_bytes {
        let _ = fs::remove_file(dest);
        return Err(format!(
            "Tệp cập nhật tải về quá nhỏ ({downloaded} bytes < {min_size_bytes} bytes)."
        ));
    }
    if let Some(expected_sz) = info.size_bytes
        && downloaded != expected_sz
    {
        let _ = fs::remove_file(dest);
        return Err(format!(
            "Kích thước tệp cập nhật không khớp ({downloaded} != {expected_sz} bytes)."
        ));
    }
    if !has_mz_header(dest) {
        let _ = fs::remove_file(dest);
        return Err("Tệp tải về không phải tệp thực thi Windows hợp lệ (thiếu MZ).".to_owned());
    }

    let actual = match sha256_file_hex(dest) {
        Ok(hash) => hash,
        Err(err) => {
            let _ = fs::remove_file(dest);
            return Err(err);
        }
    };
    if !actual.eq_ignore_ascii_case(&expected_sha) {
        let _ = fs::remove_file(dest);
        return Err(format!(
            "Kiểm tra SHA-256 thất bại (kỳ vọng {expected_sha}, thực tế {actual}). Đã xóa tệp tải về."
        ));
    }

    Ok(dest.to_path_buf())
}

/// Downloads the release executable into `pending.exe`, then verifies its size,
/// `MZ` header and SHA-256. A failed verification deletes the downloaded file.
pub fn download_pending_update(
    info: &ReleaseInfo,
    on_progress: &dyn Fn(u64, Option<u64>),
) -> Result<PathBuf, String> {
    download_and_verify_to(info, &pending_update_path(), MIN_UPDATE_BYTES, on_progress)
}

// ---------------------------------------------------------------------------
// Apply plan + hidden helper entry point.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ApplyPlan {
    pid: u32,
    pending: String,
    target: String,
    sha256: String,
    version: String,
    #[serde(default)]
    args: Vec<String>,
}

/// Writes the apply plan and starts the downloaded executable as the detached
/// update helper. The caller should close the application right afterwards.
pub fn apply_pending_update(
    pending: &Path,
    info: &ReleaseInfo,
    relaunch_args: &[String],
) -> Result<(), String> {
    let sha256 = validate_sha256_hex(
        info.sha256
            .as_deref()
            .ok_or_else(|| "Bản cập nhật thiếu mã SHA-256; từ chối cài đặt.".to_owned())?,
    )?;
    let target = std::env::current_exe()
        .map_err(|e| format!("Không xác định được tệp thực thi hiện tại: {e}"))?;
    spawn_update_helper(pending, &target, &sha256, &info.version, relaunch_args)
}

fn spawn_update_helper(
    pending: &Path,
    target: &Path,
    sha256: &str,
    version: &str,
    relaunch_args: &[String],
) -> Result<(), String> {
    if !pending.is_file() {
        return Err(format!(
            "Không tìm thấy tệp cập nhật đã tải: {}",
            pending.display()
        ));
    }
    let dir = update_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Không tạo được thư mục cập nhật: {e}"))?;
    let plan = ApplyPlan {
        pid: std::process::id(),
        pending: pending.to_string_lossy().into_owned(),
        target: target.to_string_lossy().into_owned(),
        sha256: sha256.to_owned(),
        version: version.to_owned(),
        args: relaunch_args.to_vec(),
    };
    let plan_path = dir.join("apply-plan.json");
    fs::write(
        &plan_path,
        serde_json::to_vec_pretty(&plan)
            .map_err(|e| format!("Không ghi được kế hoạch cập nhật: {e}"))?,
    )
    .map_err(|e| format!("Không ghi được kế hoạch cập nhật: {e}"))?;

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        let mut cmd = std::process::Command::new(pending);
        cmd.arg(format!("--apply-update={}", plan_path.display()));
        if let Some(parent) = target.parent() {
            cmd.current_dir(parent);
        }
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
        cmd.spawn()
            .map_err(|e| format!("Không khởi chạy được trình cập nhật: {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (&plan_path, target, relaunch_args);
        Err("Tự động cập nhật chỉ hỗ trợ Windows.".to_owned())
    }
}

/// Hidden helper entry: `tiktokTP.exe --apply-update=<plan.json>`. Never returns.
pub fn run_helper_cli(plan_path: &str) -> ! {
    let code = match run_apply_update(Path::new(plan_path)) {
        Ok(()) => 0,
        Err(err) => {
            log_update(&format!("apply-update thất bại: {err}"));
            1
        }
    };
    std::process::exit(code)
}

#[cfg(not(windows))]
fn run_apply_update(_plan_path: &Path) -> Result<(), String> {
    Err("Tự động cập nhật chỉ hỗ trợ Windows.".to_owned())
}

#[cfg(windows)]
fn run_apply_update(plan_path: &Path) -> Result<(), String> {
    let raw = fs::read_to_string(plan_path).map_err(|e| {
        format!(
            "Không đọc được kế hoạch cập nhật {}: {e}",
            plan_path.display()
        )
    })?;
    let plan: ApplyPlan =
        serde_json::from_str(&raw).map_err(|e| format!("Kế hoạch cập nhật không hợp lệ: {e}"))?;
    let pending = PathBuf::from(&plan.pending);
    let target = PathBuf::from(&plan.target);
    validate_plan(&plan, &pending, &target)?;

    log_update(&format!(
        "helper: bắt đầu thay thế {} -> {} (pid {})",
        pending.display(),
        target.display(),
        plan.pid
    ));
    verify_pending_exe(&pending, &plan.sha256)?;

    let exited = wait_for_pid_exit(plan.pid, Duration::from_secs(60));
    if !exited {
        log_update(&format!(
            "helper: pid {} chưa thoát sau 60s, tiếp tục thay thế",
            plan.pid
        ));
    }

    replace_executable(&pending, &target, &plan.sha256)?;

    let mut cmd = std::process::Command::new(&target);
    cmd.args(&plan.args);
    if let Some(parent) = target.parent() {
        cmd.current_dir(parent);
    }
    cmd.spawn()
        .map_err(|e| format!("Không khởi chạy lại được {}: {e}", target.display()))?;
    log_update(&format!(
        "helper: đã cập nhật lên v{} và khởi chạy lại",
        plan.version
    ));
    let _ = fs::remove_file(plan_path);
    Ok(())
}

fn validate_plan(plan: &ApplyPlan, pending: &Path, target: &Path) -> Result<(), String> {
    validate_sha256_hex(&plan.sha256)?;
    if plan.pid == 0 {
        return Err("Kế hoạch cập nhật thiếu PID hiện tại.".to_owned());
    }
    if !pending.is_file() {
        return Err(format!(
            "Không tìm thấy tệp cập nhật: {}",
            pending.display()
        ));
    }
    let is_exe = target
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !is_exe || target.file_name().is_none() {
        return Err(format!(
            "Tệp thực thi đích không hợp lệ: {}",
            target.display()
        ));
    }
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
        && !parent.is_dir()
    {
        return Err(format!("Thư mục đích không tồn tại: {}", parent.display()));
    }
    Ok(())
}

#[cfg(windows)]
fn verify_pending_exe(pending: &Path, expected_sha: &str) -> Result<(), String> {
    let expected_sha = validate_sha256_hex(expected_sha)?;
    let meta = fs::metadata(pending)
        .map_err(|e| format!("Không đọc được tệp cập nhật {}: {e}", pending.display()))?;
    if meta.len() < MIN_UPDATE_BYTES {
        return Err(format!(
            "Tệp cập nhật quá nhỏ ({} bytes < {MIN_UPDATE_BYTES} bytes).",
            meta.len()
        ));
    }
    if !has_mz_header(pending) {
        return Err("Tệp cập nhật không phải tệp thực thi Windows hợp lệ (thiếu MZ).".to_owned());
    }
    let actual = sha256_file_hex(pending)?;
    if !actual.eq_ignore_ascii_case(&expected_sha) {
        return Err(format!(
            "SHA-256 tệp cập nhật không khớp (kỳ vọng {expected_sha}, thực tế {actual})."
        ));
    }
    Ok(())
}

#[cfg(windows)]
#[allow(non_snake_case)]
mod win32 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn MoveFileExW(
            lpExistingFileName: *const u16,
            lpNewFileName: *const u16,
            dwFlags: u32,
        ) -> i32;
        pub fn GetLastError() -> u32;
    }
}

#[cfg(windows)]
const MOVEFILE_REPLACE_EXISTING: u32 = 0x0000_0001;
#[cfg(windows)]
const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;

#[cfg(windows)]
fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn move_file_ex(from: &Path, to: &Path, flags: u32) -> Result<(), String> {
    let from_w = wide_path(from);
    let to_w = wide_path(to);
    // SAFETY: both paths are NUL-terminated UTF-16 buffers that outlive the call.
    let ok = unsafe { win32::MoveFileExW(from_w.as_ptr(), to_w.as_ptr(), flags) };
    if ok != 0 {
        Ok(())
    } else {
        // SAFETY: GetLastError has no preconditions and reads the thread-local error code.
        let code = unsafe { win32::GetLastError() };
        Err(format!(
            "MoveFileExW({} -> {}) thất bại (mã {code})",
            from.display(),
            to.display()
        ))
    }
}

/// Waits for `pid` to exit. Returns `true` when it has exited (or the handle
/// could not be opened, which normally means the process is already gone).
#[cfg(windows)]
fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    if pid == 0 {
        return true;
    }
    // SAFETY: OpenProcess returns either a valid handle (owned and closed on
    // every path below) or an error when the process is already gone.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return true;
        };
        let start = std::time::Instant::now();
        loop {
            let res = WaitForSingleObject(handle, 250);
            if res == WAIT_OBJECT_0 {
                let _ = CloseHandle(handle);
                return true;
            }
            if res != WAIT_TIMEOUT {
                // WAIT_FAILED / WAIT_ABANDONED: stop waiting; the replacement
                // loop below still retries until locks are released.
                let _ = CloseHandle(handle);
                return true;
            }
            if start.elapsed() >= timeout {
                let _ = CloseHandle(handle);
                return false;
            }
        }
    }
}

#[cfg(windows)]
fn old_backup_path(target: &Path, file_name: &str) -> PathBuf {
    let old = target.with_file_name(format!("{file_name}.old"));
    if !old.exists() {
        return old;
    }
    let _ = fs::remove_file(&old);
    if !old.exists() {
        return old;
    }
    // A previous `.old` is still held by an older studio instance: use a unique name.
    let alt = target.with_file_name(format!("{file_name}.old.{}", std::process::id()));
    let _ = fs::remove_file(&alt);
    alt
}

/// Best-effort cleanup of the previous executable. When other studio instances
/// still run the old image, a hidden `cmd.exe` loop retries until they exit.
#[cfg(windows)]
fn cleanup_old_executable(old: &Path) {
    if fs::remove_file(old).is_ok() || !old.exists() {
        return;
    }
    let dir = update_dir();
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let script_path = dir.join("cleanup-old.cmd");
    let old_escaped = old.to_string_lossy().replace('%', "%%");
    let script = format!(
        "@echo off\r\nsetlocal\r\nset \"TARGET={old_escaped}\"\r\nset /a N=0\r\n:loop\r\nif not exist \"%TARGET%\" goto done\r\ndel /f /q \"%TARGET%\" >nul 2>&1\r\nset /a N+=1\r\nif %N% GEQ 240 goto done\r\nping -n 2 127.0.0.1 >nul\r\ngoto loop\r\n:done\r\n(goto) 2>nul & del /f /q \"%~f0\" >nul 2>&1\r\n"
    );
    if fs::write(&script_path, script).is_err() {
        return;
    }
    use std::os::windows::process::CommandExt as _;
    let mut cmd = std::process::Command::new("cmd.exe");
    cmd.arg("/C").arg(&script_path);
    cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    let _ = cmd.spawn();
}

/// Replaces `target` with `pending`, verifying the staged copy against
/// `expected_sha` before it can become the live executable.
///
/// A staging file in the target's own directory is written first, so the target
/// is never truncated in place. We try an atomic `MoveFileExW` with
/// `REPLACE_EXISTING`; while another instance locks the running image we rename
/// the old executable to `.old` and move the verified staging file into place.
/// Every attempt is retried for up to ~21 seconds to ride out transient AV/indexer locks.
#[cfg(windows)]
fn replace_executable(pending: &Path, target: &Path, expected_sha: &str) -> Result<(), String> {
    let expected_sha = validate_sha256_hex(expected_sha)?;
    let target_dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("Đường dẫn đích không hợp lệ: {}", target.display()))?;
    let file_name = target
        .file_name()
        .ok_or_else(|| format!("Đường dẫn đích không hợp lệ: {}", target.display()))?
        .to_string_lossy()
        .into_owned();
    let staging = target_dir.join(format!("{file_name}.new"));
    let mut last_err = String::new();

    for attempt in 0..60u32 {
        let staging_ok = staging.is_file()
            && sha256_file_hex(&staging)
                .map(|h| h.eq_ignore_ascii_case(&expected_sha))
                .unwrap_or(false);
        if !staging_ok {
            let _ = fs::remove_file(&staging);
            if let Err(err) = fs::copy(pending, &staging) {
                last_err = format!(
                    "không ghi được tệp cập nhật tạm {}: {err}",
                    staging.display()
                );
                std::thread::sleep(Duration::from_millis(350));
                continue;
            }
            let actual = sha256_file_hex(&staging)?;
            if !actual.eq_ignore_ascii_case(&expected_sha) {
                let _ = fs::remove_file(&staging);
                return Err(format!(
                    "Bản sao tệp cập nhật tạm không khớp SHA-256 (kỳ vọng {expected_sha}, thực tế {actual})."
                ));
            }
        }

        // 1) Direct atomic replacement of the executable.
        match move_file_ex(
            &staging,
            target,
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        ) {
            Ok(()) => {
                log_update(&format!(
                    "helper: thay thế trực tiếp thành công sau {} lần thử",
                    attempt + 1
                ));
                return Ok(());
            }
            Err(err) => last_err = err,
        }

        // 2) The running image is locked: rename it to `.old`, then move the new
        //    executable into the original path. Running instances keep their old
        //    mapping; new launches and the relaunch use the updated file.
        if target.exists() {
            let old = old_backup_path(target, &file_name);
            if let Err(err) = move_file_ex(target, &old, MOVEFILE_WRITE_THROUGH) {
                last_err = format!("không đổi tên được tệp đang chạy: {err}");
            } else {
                match move_file_ex(&staging, target, MOVEFILE_WRITE_THROUGH) {
                    Ok(()) => {
                        log_update(&format!(
                            "helper: đã thay thế qua bản .old ({}) sau {} lần thử",
                            old.display(),
                            attempt + 1
                        ));
                        cleanup_old_executable(&old);
                        return Ok(());
                    }
                    Err(err) => {
                        last_err = format!("không đặt được tệp mới vào chỗ cũ: {err}");
                        if !target.exists() {
                            let _ = move_file_ex(
                                &old,
                                target,
                                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                            );
                        }
                    }
                }
            }
        }

        std::thread::sleep(Duration::from_millis(350));
    }

    let _ = fs::remove_file(&staging);
    Err(format!(
        "Không thể thay thế tệp thực thi sau 60 lần thử: {last_err}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_exe(len: usize) -> Vec<u8> {
        let mut bytes = vec![0x90u8; len.max(65_540)];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        bytes
    }

    fn temp_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tiktoktp-updater-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sha256_matches_nist_vectors_and_streaming_file() {
        assert_eq!(
            sha256_bytes_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_bytes_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );

        // Multi-chunk (> 64 KB) streaming file check.
        let mut payload = vec![0x5Au8; 140_000];
        payload[0] = b'M';
        payload[1] = b'Z';
        let expected = sha256_bytes_hex(&payload);
        let dir = temp_test_dir("sha");
        let tmp_file = dir.join("payload.bin");
        fs::write(&tmp_file, &payload).unwrap();
        let actual = sha256_file_hex(&tmp_file).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(actual, expected);
    }

    #[test]
    fn semver_is_newer_version_matrix() {
        assert!(is_newer_version("1.6.5", "1.7.0"));
        assert!(is_newer_version("1.7.0", "1.7.1"));
        assert!(is_newer_version("1.7.0", "1.8.0"));
        assert!(is_newer_version("1.7.0", "2.0.0"));
        assert!(!is_newer_version("1.7.0", "v1.7.0"));
        assert!(!is_newer_version("1.7.0", "V1.7.0"));
        assert!(!is_newer_version("1.7.0", "0.9.9"));
        assert!(!is_newer_version("1.7.0", "1.6.9"));
        assert!(!is_newer_version("1.7.0", "1.7.0-beta.1"));
        assert!(!is_newer_version("1.7.0", "1.7.0-rc.2"));
        assert!(is_newer_version("1.7.0-beta.1", "1.7.0"));
        assert!(is_newer_version("1.7.0-beta.1", "1.7.0-beta.2"));
        assert!(is_newer_version("1.7.0-beta.1", "1.7.0-rc.1"));
        assert!(!is_newer_version("1.7.0-rc.1", "1.7.0-beta.9"));
        assert!(is_newer_version("1.7.0", "1.7.1-rc.1"));
        assert!(!is_newer_version("1.7.0", "invalid"));
    }

    #[test]
    fn parses_latest_json_and_github_release_api_json() {
        let valid_sha = "a".repeat(64);
        let latest_json = format!(
            r#"{{"version":"1.8.0","tag":"v1.8.0","url":"https://github.com/namhbcf1/tiktokTP/releases/download/v1.8.0/tiktokTP.exe","sha256":"{}","size":28600000,"notes":"Bản mới"}}"#,
            valid_sha.to_uppercase()
        );
        let parsed = parse_latest_json(&latest_json).unwrap();
        assert_eq!(parsed.version, "1.8.0");
        assert_eq!(parsed.tag, "v1.8.0");
        assert_eq!(parsed.sha256.as_deref(), Some(valid_sha.as_str()));
        assert_eq!(parsed.size_bytes, Some(28_600_000));
        assert_eq!(parsed.notes.as_deref(), Some("Bản mới"));

        let minimal_latest = format!(
            r#"{{"version":"v1.8.1","url":"https://github.com/namhbcf1/tiktokTP/releases/download/v1.8.1/tiktokTP.exe","sha256":"{valid_sha}","size":28600001}}"#
        );
        let parsed_min = parse_latest_json(&minimal_latest).unwrap();
        assert_eq!(parsed_min.version, "1.8.1");
        assert_eq!(parsed_min.tag, "v1.8.1");
        assert_eq!(parsed_min.sha256.as_deref(), Some(valid_sha.as_str()));
        assert_eq!(parsed_min.notes, None);

        // Missing or malformed hash/size must be rejected: never install unverified.
        assert!(
            parse_latest_json(
                r#"{"version":"1.8.2","url":"https://github.com/namhbcf1/tiktokTP/releases/download/v1.8.2/tiktokTP.exe","size":100}"#
            )
            .is_err()
        );
        assert!(
            parse_latest_json(&format!(
                r#"{{"version":"1.8.2","url":"https://github.com/namhbcf1/tiktokTP/releases/download/v1.8.2/tiktokTP.exe","sha256":"{valid_sha}"}}"#
            ))
            .is_err()
        );
        assert!(
            parse_latest_json(&format!(
                r#"{{"version":"1.8.2","url":"http://example.com/tiktokTP.exe","sha256":"{valid_sha}","size":100}}"#
            ))
            .is_err()
        );

        let gh_api_json = format!(
            r#"{{
                "tag_name": "v1.8.0",
                "draft": false,
                "body": "Ghi chú phát hành",
                "assets": [
                    {{"name": "latest.json", "browser_download_url": "https://github.com/namhbcf1/tiktokTP/releases/download/v1.8.0/latest.json", "size": 300}},
                    {{"name": "tiktokTP.exe", "browser_download_url": "https://github.com/namhbcf1/tiktokTP/releases/download/v1.8.0/tiktokTP.exe", "size": 28600000, "digest": "sha256:{valid_sha}"}}
                ]
            }}"#
        );
        let gh_parsed = parse_github_release_api_json(&gh_api_json).unwrap();
        assert_eq!(gh_parsed.version, "1.8.0");
        assert_eq!(gh_parsed.tag, "v1.8.0");
        assert!(gh_parsed.download_url.ends_with("tiktokTP.exe"));
        assert_eq!(gh_parsed.sha256.as_deref(), Some(valid_sha.as_str()));
        assert_eq!(gh_parsed.size_bytes, Some(28_600_000));
        assert_eq!(gh_parsed.notes.as_deref(), Some("Ghi chú phát hành"));

        // The API fallback must not pick a non-executable or an asset without digest.
        assert!(parse_github_release_api_json(r#"{"tag_name":"v1.8.0","assets":[]}"#).is_err());
        assert!(
            parse_github_release_api_json(
                r#"{"tag_name":"v1.8.0","assets":[{"name":"tiktokTP.exe","browser_download_url":"https://github.com/namhbcf1/tiktokTP/releases/download/v1.8.0/tiktokTP.exe","size":100}]}"#
            )
            .is_err()
        );
        assert!(
            parse_github_release_api_json(
                r#"{"tag_name":"v1.8.0","draft":true,"assets":[{"name":"tiktokTP.exe","browser_download_url":"https://github.com/namhbcf1/tiktokTP/releases/download/v1.8.0/tiktokTP.exe","digest":"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}"#
            )
            .is_err()
        );
    }

    #[test]
    fn url_validation_allows_https_and_loopback_only() {
        assert_eq!(
            parse_http_url(
                "https://github.com/namhbcf1/tiktokTP/releases/latest/download/latest.json"
            )
            .unwrap(),
            (
                true,
                "github.com".to_owned(),
                443,
                "/namhbcf1/tiktokTP/releases/latest/download/latest.json".to_owned()
            )
        );
        assert_eq!(
            parse_http_url("http://127.0.0.1:50123/tiktokTP.exe").unwrap(),
            (
                false,
                "127.0.0.1".to_owned(),
                50123,
                "/tiktokTP.exe".to_owned()
            )
        );
        assert!(parse_http_url("http://github.com/namhbcf1/tiktokTP").is_err());
        assert!(parse_http_url("http://192.168.1.50/tiktokTP.exe").is_err());
        assert!(parse_http_url("ftp://github.com/tiktokTP.exe").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn loopback_download_verifies_size_mz_and_sha256() {
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};
        use std::thread;

        let mut pe_bytes = fake_exe(70_000);
        pe_bytes[0] = b'M';
        pe_bytes[1] = b'Z';
        let expected_sha = sha256_bytes_hex(&pe_bytes);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let payload_arc = Arc::new(pe_bytes);
        let srv_payload = Arc::clone(&payload_arc);

        let srv = thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut req_buf = [0u8; 1024];
                let _ = stream.read(&mut req_buf);
                let req_txt = String::from_utf8_lossy(&req_buf);
                if req_txt.contains("GET /bad-mz.exe") {
                    let bad_body = b"NOT_AN_EXE_PAYLOAD";
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bad_body.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(bad_body);
                } else {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        srv_payload.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(&srv_payload);
                }
            }
        });

        let dir = temp_test_dir("download");
        let dest = dir.join("pending.exe");
        let url = format!("http://127.0.0.1:{port}/tiktokTP.exe");

        // 1. Valid multi-chunk (> 64 KB) MZ + uppercase SHA-256 download succeeds.
        let progress_calls = Arc::new(Mutex::new(Vec::<(u64, Option<u64>)>::new()));
        let pc_cb = Arc::clone(&progress_calls);
        let good_info = ReleaseInfo {
            version: "99.0.1".to_owned(),
            tag: "v99.0.1".to_owned(),
            download_url: url.clone(),
            sha256: Some(expected_sha.to_uppercase()),
            size_bytes: Some(payload_arc.len() as u64),
            notes: None,
        };
        let path = download_and_verify_to(&good_info, &dest, 65_536, &move |dl, tot| {
            pc_cb.lock().unwrap().push((dl, tot));
        })
        .expect("valid loopback download should pass size + MZ + SHA-256");
        assert_eq!(path, dest);
        assert!(path.exists());
        assert!(!dest.with_extension("part").exists());
        {
            let calls = progress_calls.lock().unwrap();
            assert!(!calls.is_empty());
            assert_eq!(
                calls.last().copied(),
                Some((payload_arc.len() as u64, Some(payload_arc.len() as u64)))
            );
        }
        let _ = fs::remove_file(&path);

        // 2. SHA-256 mismatch must fail and delete the downloaded file.
        let bad_sha_info = ReleaseInfo {
            version: "99.0.1".to_owned(),
            tag: "v99.0.1".to_owned(),
            download_url: url.clone(),
            sha256: Some("0".repeat(64)),
            size_bytes: Some(payload_arc.len() as u64),
            notes: None,
        };
        let err = download_and_verify_to(&bad_sha_info, &dest, 65_536, &|_, _| {})
            .expect_err("SHA-256 mismatch must be rejected");
        assert!(err.contains("SHA-256"));
        assert!(!dest.exists());
        assert!(!dest.with_extension("part").exists());

        // 3. Declared size mismatch must fail and delete the downloaded file.
        let bad_size_info = ReleaseInfo {
            version: "99.0.1".to_owned(),
            tag: "v99.0.1".to_owned(),
            download_url: url.clone(),
            sha256: Some(expected_sha.clone()),
            size_bytes: Some(payload_arc.len() as u64 + 1),
            notes: None,
        };
        let err = download_and_verify_to(&bad_size_info, &dest, 65_536, &|_, _| {})
            .expect_err("size mismatch must be rejected");
        assert!(err.contains("Kích thước"));
        assert!(!dest.exists());

        // 4. Missing SHA-256 is refused before any network access.
        let no_sha_info = ReleaseInfo {
            version: "99.0.1".to_owned(),
            tag: "v99.0.1".to_owned(),
            download_url: url.clone(),
            sha256: None,
            size_bytes: Some(payload_arc.len() as u64),
            notes: None,
        };
        let err = download_and_verify_to(&no_sha_info, &dest, 65_536, &|_, _| {})
            .expect_err("missing SHA-256 must be rejected");
        assert!(err.contains("SHA-256"));
        assert!(!dest.exists());

        // 5. Non-MZ payload is rejected even with relaxed test min size.
        let bad_body = b"NOT_AN_EXE_PAYLOAD";
        let bad_mz_info = ReleaseInfo {
            version: "99.0.1".to_owned(),
            tag: "v99.0.1".to_owned(),
            download_url: format!("http://127.0.0.1:{port}/bad-mz.exe"),
            sha256: Some(sha256_bytes_hex(bad_body)),
            size_bytes: Some(bad_body.len() as u64),
            notes: None,
        };
        let mz_err = download_and_verify_to(&bad_mz_info, &dest, 1, &|_, _| {})
            .expect_err("missing MZ header must be rejected");
        assert!(mz_err.contains("MZ"));

        let _ = srv.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn replace_executable_swaps_target_and_keeps_no_staging_file() {
        let dir = temp_test_dir("replace");
        let target = dir.join("tiktokTP.exe");
        let pending = dir.join("pending.exe");
        let old_bytes = fake_exe(70_000);
        let mut new_bytes = fake_exe(72_000);
        new_bytes[10] = 0x42;
        let new_sha = sha256_bytes_hex(&new_bytes);
        fs::write(&target, &old_bytes).unwrap();
        fs::write(&pending, &new_bytes).unwrap();

        replace_executable(&pending, &target, &new_sha).expect("unlocked replace should succeed");
        assert_eq!(fs::read(&target).unwrap(), new_bytes);
        assert!(!dir.join("tiktokTP.exe.new").exists());
        assert!(
            pending.exists(),
            "pending.exe must remain for the helper record"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn replace_executable_rolls_back_when_sha_mismatch_is_detected() {
        let dir = temp_test_dir("replace-bad");
        let target = dir.join("tiktokTP.exe");
        let pending = dir.join("pending.exe");
        let old_bytes = fake_exe(70_000);
        let new_bytes = fake_exe(72_000);
        fs::write(&target, &old_bytes).unwrap();
        fs::write(&pending, &new_bytes).unwrap();

        let err = replace_executable(&pending, &target, &"0".repeat(64)).unwrap_err();
        assert!(err.contains("SHA-256"));
        assert_eq!(fs::read(&target).unwrap(), old_bytes);
        assert!(!dir.join("tiktokTP.exe.new").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_plan_roundtrips_and_validates_paths() {
        let dir = temp_test_dir("plan");
        let pending = dir.join("pending.exe");
        fs::write(&pending, fake_exe(70_000)).unwrap();
        let plan = ApplyPlan {
            pid: 1234,
            pending: pending.to_string_lossy().into_owned(),
            target: dir.join("tiktokTP.exe").to_string_lossy().into_owned(),
            sha256: "a".repeat(64),
            version: "1.7.0".to_owned(),
            args: vec!["--profile=2".to_owned()],
        };
        let json = serde_json::to_string(&plan).unwrap();
        let parsed: ApplyPlan = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, plan);
        assert!(validate_plan(&parsed, &pending, Path::new(&parsed.target)).is_ok());

        let mut bad = parsed.clone();
        bad.sha256 = "xyz".to_owned();
        assert!(validate_plan(&bad, &pending, Path::new(&parsed.target)).is_err());

        let mut bad_target = parsed.clone();
        bad_target.target = dir.join("not-an-exe.txt").to_string_lossy().into_owned();
        assert!(validate_plan(&bad_target, &pending, Path::new(&bad_target.target)).is_err());

        let missing = dir.join("missing.exe");
        assert!(validate_plan(&parsed, &missing, Path::new(&parsed.target)).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_version_is_release_version_or_newer() {
        // Guard against an accidental version downgrade back to the upstream 1.6.5.
        assert!(
            !is_newer_version(APP_VERSION, "1.6.9"),
            "APP_VERSION should be at least 1.7.0, got {APP_VERSION}"
        );
        assert!(
            is_newer_version("1.6.5", APP_VERSION),
            "APP_VERSION should be newer than upstream 1.6.5, got {APP_VERSION}"
        );
    }
}
