//! 状态：`~/Library/Application Support/RecentFolderDock/state.json`
//!
//! 派生历史（可删 = 清空缓存）。主线程读写，原子写（tmp + rename）。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct MruEntry {
    pub last_ts: i64,
    pub app: String,
    pub count: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct AppHistory {
    pub last_path: String,
    pub last_ts: i64,
    pub path_counts: BTreeMap<String, u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct JumpRecord {
    pub ts: i64,
    pub path: String,
    pub app: String,
    pub ok: bool,
    pub method: String,
    pub dur_ms: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct State {
    pub version: u32,
    pub own_mru: BTreeMap<String, MruEntry>,
    pub app_history: BTreeMap<String, AppHistory>,
    pub counts: BTreeMap<String, u64>,
    pub jumps: Vec<JumpRecord>,
}

impl Default for State {
    fn default() -> Self {
        State {
            version: 1,
            own_mru: BTreeMap::new(),
            app_history: BTreeMap::new(),
            counts: BTreeMap::new(),
            jumps: Vec::new(),
        }
    }
}

pub const MAX_JUMPS: usize = 200;

impl State {
    pub fn load() -> State {
        Self::load_from(&crate::config::state_path())
    }

    pub fn load_from(path: &Path) -> State {
        match std::fs::read(path) {
            Ok(b) => serde_json::from_slice::<State>(&b)
                .unwrap_or_default()
                .sanitized(),
            Err(_) => State::default(),
        }
    }

    fn sanitized(mut self) -> Self {
        self.version = 1;
        if self.jumps.len() > MAX_JUMPS {
            let start = self.jumps.len() - MAX_JUMPS;
            self.jumps = self.jumps[start..].to_vec();
        }
        self
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&crate::config::state_path())
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        let s = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        crate::config::atomic_write(path, s.as_bytes())
    }

    /// 记录一次跳转（mutating）。成功才更新 own_mru / app_history / counts。
    pub fn record_jump(
        &mut self,
        path: &str,
        app: &str,
        ok: bool,
        method: &str,
        dur_ms: u64,
        now: i64,
    ) {
        self.jumps.push(JumpRecord {
            ts: now,
            path: path.to_string(),
            app: app.to_string(),
            ok,
            method: method.to_string(),
            dur_ms,
        });
        if self.jumps.len() > MAX_JUMPS {
            let start = self.jumps.len() - MAX_JUMPS;
            self.jumps = self.jumps[start..].to_vec();
        }
        if ok {
            let e = self.own_mru.entry(path.to_string()).or_default();
            e.last_ts = now;
            e.app = app.to_string();
            e.count += 1;
            *self.counts.entry(path.to_string()).or_insert(0) += 1;
            if !app.is_empty() {
                let h = self.app_history.entry(app.to_string()).or_default();
                h.last_path = path.to_string();
                h.last_ts = now;
                *h.path_counts.entry(path.to_string()).or_insert(0) += 1;
            }
        }
    }

    /// 7 天内该路径的成功跳转次数（用于 freq_score）。
    pub fn recent_jump_count(&self, path: &str, now: i64) -> u64 {
        let cutoff = now - 7 * 86400;
        self.jumps
            .iter()
            .filter(|j| j.ok && j.ts >= cutoff && j.path == path)
            .count() as u64
    }

    /// 统计汇总（`--stats`）。
    pub fn summary(&self, now: i64) -> StatsSummary {
        let total = self.jumps.len();
        let ok_count = self.jumps.iter().filter(|j| j.ok).count();
        let mut by_method: BTreeMap<String, usize> = BTreeMap::new();
        let mut by_app: BTreeMap<String, usize> = BTreeMap::new();
        let mut ok_dur: Vec<u64> = Vec::new();
        for j in &self.jumps {
            if j.ok {
                *by_method.entry(j.method.clone()).or_insert(0) += 1;
                *by_app.entry(j.app.clone()).or_insert(0) += 1;
                ok_dur.push(j.dur_ms);
            }
        }
        let avg_dur_ms = if ok_dur.is_empty() {
            0
        } else {
            ok_dur.iter().sum::<u64>() / ok_dur.len() as u64
        };
        let mut top_paths: Vec<(String, u64)> =
            self.counts.iter().map(|(k, v)| (k.clone(), *v)).collect();
        top_paths.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        top_paths.truncate(10);
        let last_7d = self
            .jumps
            .iter()
            .filter(|j| j.ts >= now - 7 * 86400)
            .count();
        StatsSummary {
            total,
            ok: ok_count,
            success_rate: if total == 0 {
                0.0
            } else {
                ok_count as f64 / total as f64
            },
            by_method,
            by_app,
            avg_dur_ms,
            top_paths,
            last_7d,
            own_mru_count: self.own_mru.len(),
            app_count: self.app_history.len(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct StatsSummary {
    pub total: usize,
    pub ok: usize,
    pub success_rate: f64,
    pub by_method: BTreeMap<String, usize>,
    pub by_app: BTreeMap<String, usize>,
    pub avg_dur_ms: u64,
    pub top_paths: Vec<(String, u64)>,
    pub last_7d: usize,
    pub own_mru_count: usize,
    pub app_count: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_and_recent() {
        let mut s = State::default();
        let now = 1_800_000_000i64;
        s.record_jump("/a", "com.apple.TextEdit", true, "ax_value", 120, now - 100);
        s.record_jump("/a", "com.apple.TextEdit", true, "ax_value", 130, now - 10);
        s.record_jump("/b", "com.apple.Safari", false, "clipboard", 50, now);
        // 8 天前的不计入 7 日窗口
        s.record_jump("/old", "x", true, "ax_value", 100, now - 8 * 86400);
        assert_eq!(s.recent_jump_count("/a", now), 2);
        assert_eq!(s.recent_jump_count("/b", now), 0);
        assert_eq!(s.recent_jump_count("/old", now), 0);
        assert_eq!(s.own_mru["/a"].count, 2);
        assert_eq!(s.own_mru["/a"].app, "com.apple.TextEdit");
        assert_eq!(s.app_history["com.apple.TextEdit"].last_path, "/a");
        assert_eq!(s.app_history["com.apple.TextEdit"].path_counts["/a"], 2);
        assert_eq!(s.counts["/a"], 2);
        assert!(!s.own_mru.contains_key("/b"), "失败不写 own_mru");
        let sum = s.summary(now);
        assert_eq!(sum.total, 4);
        assert_eq!(sum.ok, 3);
        assert_eq!(sum.by_method["ax_value"], 3);
        assert_eq!(sum.avg_dur_ms, (120 + 130 + 100) / 3);
    }

    #[test]
    fn jumps_ring_buffer_caps() {
        let mut s = State::default();
        for i in 0..(MAX_JUMPS + 30) {
            s.record_jump(&format!("/p{i}"), "app", true, "ax_value", 1, i as i64);
        }
        assert_eq!(s.jumps.len(), MAX_JUMPS);
        assert_eq!(
            s.jumps.last().unwrap().path,
            format!("/p{}", MAX_JUMPS + 29)
        );
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("rfd-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("state.json");
        let mut s = State::default();
        s.record_jump("/a", "app", true, "ax_value", 100, 1000);
        s.save_to(&p).unwrap();
        let got = State::load_from(&p);
        assert_eq!(got, s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
