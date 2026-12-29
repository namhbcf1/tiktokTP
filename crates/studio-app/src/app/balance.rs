use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct Balance {
    last: Option<Instant>,
    pub sent_fps: Option<f64>,
    pub sample_at: Option<Instant>,
    pub syncing: bool,
    pub new_drops: i64,
    pub floor_ms: u64,
    pub max_dim: u32,
    hot_until: Option<Instant>,
}

fn allocation(sessions: usize, focused: bool, hot: bool) -> (u64, u32) {
    // Preview limits only. The MediaSDK encoder remains on the hardware clock.
    match (hot, focused, sessions) {
        (true, false, _) => (250, 480),
        (true, true, _) => (83, 800),
        (_, false, 3..) => (125, 640),
        (_, true, 3..) => (42, 960),
        (_, false, 2) => (83, 720),
        (_, true, 2) => (33, 1080),
        _ => (0, u32::MAX),
    }
}

impl Balance {
    pub fn fresh(&self) -> bool {
        self.sample_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(12))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        focused: bool,
        live: bool,
        gpu: f64,
        cpu: f64,
        fps: f64,
        bitrate: f64,
        drops: i64,
        delay: i64,
    ) {
        if self
            .last
            .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        let now = Instant::now();
        self.last = Some(now);
        let Some(base) = std::env::var_os("LOCALAPPDATA") else {
            return;
        };
        let dir = PathBuf::from(base).join("TPHealth");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let slot = studio_core::bridge_client::active_profile_slot().clamp(1, 3);
        let mut sessions = 1;
        let mut stressed = live && (gpu >= 85.0 || cpu >= 85.0 || (fps > 0.0 && fps < 55.0));
        for i in 1..=3 {
            if i == slot {
                continue;
            }
            let path = dir.join(format!("tp{i}.json"));
            if !std::fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok()?.elapsed().ok())
                .is_some_and(|age| age.as_secs() < 6)
            {
                continue;
            }
            let Ok(data) = std::fs::read(path) else {
                continue;
            };
            let Ok(v) = serde_json::from_slice::<Value>(&data) else {
                continue;
            };
            sessions += 1;
            stressed |= v["live"] == true
                && (v["gpu"].as_f64().unwrap_or(0.) >= 85.
                    || v["cpu"].as_f64().unwrap_or(0.) >= 85.
                    || (v["fresh"] == true
                        && (v["newDrops"].as_i64().unwrap_or(0) > 0
                            || v["sentFps"]
                                .as_f64()
                                .is_some_and(|fps| fps > 0.0 && fps < 55.0))));
        }
        if stressed {
            self.hot_until = Some(now + Duration::from_secs(12));
        }
        let hot = self.hot_until.is_some_and(|t| t > now);
        (self.floor_ms, self.max_dim) = allocation(sessions, focused, hot);
        let tmp = dir.join(format!("tp{slot}.tmp"));
        let data = json!({"live":live,"fps":fps,"gpu":gpu,"cpu":cpu,"kbps":bitrate,"drops":drops,"delay":delay,
            "sentFps":self.sent_fps,"fresh":self.fresh(),"syncing":self.syncing,"newDrops":self.new_drops,
            "previewMs":self.floor_ms,"hot":hot,"sessions":sessions,"focused":focused});
        if std::fs::write(&tmp, data.to_string()).is_ok() {
            let _ = std::fs::rename(tmp, dir.join(format!("tp{slot}.json")));
        }
    }
}
#[test]
fn three_profiles_keep_focused_editor_responsive() {
    assert_eq!(allocation(1, true, false).0, 0);
    assert!(allocation(3, false, false).0 > allocation(3, true, false).0);
    assert!(allocation(3, false, true).0 > allocation(3, false, false).0);
    assert!(allocation(3, false, true).1 < allocation(3, true, true).1);
}
