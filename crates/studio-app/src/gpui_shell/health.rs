use serde_json::Value;
use std::{path::Path, time::Duration};

#[derive(Default, PartialEq)]
pub(super) struct Card {
    pub status: &'static str,
    pub warning: bool,
    pub output: String,
    pub source: String,
    pub link: String,
}

fn read(dir: &Path, name: &str) -> Value {
    let path = dir.join(format!("{name}.json"));
    if !std::fs::metadata(&path)
        .ok()
        .and_then(|m| m.modified().ok()?.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(6))
    {
        return Value::Null;
    }
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub(super) fn read_cards() -> [Card; 3] {
    let Some(root) = std::env::var_os("LOCALAPPDATA") else {
        return Default::default();
    };
    let dir = Path::new(&root).join("TPHealth");
    let router = read(&dir, "router");
    std::array::from_fn(|i| {
        let n = i + 1;
        card(
            &read(&dir, &format!("tp{n}")),
            &read(&dir, &format!("lan{n}")),
            &read(&dir, &format!("net{n}")),
            &router["slots"][i],
        )
    })
}

fn card(tp: &Value, lan: &Value, net: &Value, audio: &Value) -> Card {
    let live = tp["live"] == true;
    let fresh = tp["fresh"] == true;
    let fps = tp["sentFps"]
        .as_f64()
        .or_else(|| tp["fps"].as_f64())
        .unwrap_or_default();
    let kbps = tp["kbps"].as_f64().unwrap_or_default();
    let delay = tp["delay"].as_i64().unwrap_or_default();
    let drops = tp["drops"].as_i64().unwrap_or_default();
    let source_fps = lan["fps"].as_f64().unwrap_or_default();
    let sound = if lan["audio"] != true || audio["active"] != true {
        "Mất tiếng LAN"
    } else if audio["enabled"] != true {
        "Game tắt tiếng"
    } else if audio["connected"] != true {
        "Chờ PCM"
    } else if audio["signal"] != true {
        "Game im lặng"
    } else {
        "Có tiếng"
    };
    let (status, warning) = if live && tp["syncing"] == true {
        ("Nối lại", true)
    } else if live && !fresh {
        ("Chờ số liệu", true)
    } else if live && (fps < 1. || kbps <= 0.) {
        ("Ngừng gửi", true)
    } else if live && (delay >= 800 || tp["newDrops"].as_i64().unwrap_or_default() > 0) {
        ("Trễ LIVE", true)
    } else if live && fps < 55. {
        ("FPS gửi thấp", true)
    } else if live && kbps < 6000. && lan["motion"].as_u64().unwrap_or_default() >= 12 {
        ("Cảnh động thiếu bitrate", true)
    } else if lan.is_null() {
        if live {
            ("Đang LIVE", false)
        } else {
            ("Đã mở", false)
        }
    } else if lan["video"] != true || source_fps <= 0. {
        ("Chờ hình", true)
    } else if sound != "Có tiếng" {
        ("Kiểm tra âm", true)
    } else if source_fps < 55. {
        ("FPS thấp", true)
    } else if net["loss"].as_f64().unwrap_or_default() >= 3.
        || net["jitter"].as_f64().unwrap_or_default() > 8.
    {
        ("LAN yếu", true)
    } else if live {
        ("Đang LIVE", false)
    } else {
        ("Có tín hiệu", false)
    };
    let output = if live && fresh {
        format!("Gửi {:.1} Mbps · {fps:.0} FPS", kbps / 1000.)
    } else if live {
        "Chờ dữ liệu TikTok".into()
    } else {
        "Chưa phát LIVE".into()
    };
    let source = if lan.is_null() {
        "Chưa có dữ liệu LAN".into()
    } else {
        let name = match (lan["sourceWidth"].as_u64(), lan["gpuScale"].as_bool()) {
            (Some(2560), Some(true)) => "2K → FHD GPU",
            (Some(2560), _) => "2K → FHD CPU",
            _ => "LAN",
        };
        format!("{name} {source_fps:.0} FPS · {sound}")
    };
    let link = if live && fresh {
        format!("{delay} ms · Rớt {drops} hình")
    } else if let Some(rate) = net["mbps"].as_f64() {
        if let Some(loss) = net["loss"].as_f64() {
            format!("LAN {rate:.1} Mbps · Mất {loss:.1}%")
        } else {
            format!("LAN {rate:.1} Mbps")
        }
    } else {
        "—".into()
    };
    Card {
        status,
        warning,
        output,
        source,
        link,
    }
}

#[test]
fn stale_stats_never_show_success() {
    use serde_json::json;
    let mut tp = json!({"live":true,"fresh":false,"fps":60,"kbps":11900});
    let none = Value::Null;
    let view = card(&tp, &none, &none, &none);
    assert!(view.warning && !view.output.contains("11.9"));
    tp["fresh"] = json!(true);
    assert!(card(&tp, &none, &none, &none).output.contains("11.9"));
    tp["sentFps"] = json!(40);
    assert_eq!(card(&tp, &none, &none, &none).status, "FPS gửi thấp");
    tp["sentFps"] = json!(60);
    tp["delay"] = json!(1222);
    assert!(card(&tp, &none, &none, &none).warning);
}
