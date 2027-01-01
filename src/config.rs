//! 配置与频次统计层：零依赖 UTF-8 明文（config.ini / usage.tsv），AI 可直接读写管理。
//!
//! 选 ini/tsv 而非 JSON：Windows 路径含反斜杠，JSON 需要双转义，
//! 对 AI 与人工编辑都是易错点；本格式零依赖、零转义、可回滚。
//! 文件位于 `%LOCALAPPDATA%\RecentFolderDock\`，解析失败一律回退默认值，绝不崩溃。

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const CONFIG_FILE: &str = "config.ini";
const USAGE_FILE: &str = "usage.tsv";
const USAGE_MAX_ENTRIES: usize = 200;
const USAGE_TTL_DAYS: u64 = 60;
const HALF_LIFE_DAYS: f64 = 7.0;

/// 可热加载的运行配置。
#[derive(Debug, Clone)]
pub struct Config {
    pub auto_popup: bool,
    pub motion: bool,
    pub max_items: usize,
    /// 展开列表无操作自动收起毫秒数；默认 30 秒。
    pub collapse_ms: u32,
    /// 无锚点胶囊（热键/托盘呼出）闲置自动隐藏秒数；默认 30，0 = 关闭。
    pub pill_hide_secs: u32,
    pub pinned: Vec<String>,
    pub banned: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            auto_popup: true,
            motion: true,
            max_items: 15,
            collapse_ms: 30_000,
            pill_hide_secs: 30,
            pinned: Vec::new(),
            banned: Vec::new(),
        }
    }
}

/// 数据目录：`%LOCALAPPDATA%\RecentFolderDock`。
pub fn data_dir() -> Option<PathBuf> {
    let local = std::env::var("LOCALAPPDATA").ok()?;
    let dir = PathBuf::from(local).join("RecentFolderDock");
    fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// 当前 Unix 秒（用于频次衰减与过期清理）。
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// 原子写：先写同目录临时文件再 rename，避免进程中断留下半截文件。
/// 注意不要先 remove 旧文件 —— `std::fs::rename` 在 Windows 自带
/// REPLACE_EXISTING，直接改名覆盖；先删会在「删了旧的、新的没写上」
/// 的窗口里把配置弄丢。
fn atomic_write(path: &PathBuf, text: &str) -> bool {
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, text).is_err() {
        return false;
    }
    fs::rename(&tmp, path).is_ok()
}

impl Config {
    /// 读配置；文件不存在或任一行非法时，保留默认值继续运行。
    pub fn load() -> Self {
        let mut cfg = Self::default();
        let Some(text) = data_dir().and_then(|d| fs::read_to_string(d.join(CONFIG_FILE)).ok())
        else {
            return cfg;
        };
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, val)) = line.split_once('=') else {
                continue;
            };
            let (key, val) = (key.trim(), val.trim());
            match key {
                "auto_popup" => cfg.auto_popup = parse_bool(val),
                "motion" => cfg.motion = parse_bool(val),
                "max_items" => {
                    if let Ok(n) = val.parse::<usize>() {
                        cfg.max_items = n.clamp(3, 20);
                    }
                }
                "collapse_ms" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.collapse_ms = n.clamp(5_000, 60_000);
                    }
                }
                "pill_hide_secs" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.pill_hide_secs = n.clamp(0, 300);
                    }
                }
                "pinned" if !val.is_empty() => cfg.pinned.push(val.to_string()),
                "banned" if !val.is_empty() => cfg.banned.push(val.to_string()),
                _ => {}
            }
        }
        cfg
    }

    /// 写回配置（供 CLI 管理使用）。
    pub fn save(&self) -> bool {
        let Some(dir) = data_dir() else {
            return false;
        };
        let mut out = String::from("# 最近文件夹快跳配置（UTF-8，AI 可直接编辑）\n");
        out.push_str(&format!("auto_popup={}\n", self.auto_popup));
        out.push_str(&format!("motion={}\n", self.motion));
        out.push_str(&format!("max_items={}\n", self.max_items));
        out.push_str(&format!("collapse_ms={}\n", self.collapse_ms));
        out.push_str(&format!("pill_hide_secs={}\n", self.pill_hide_secs));
        for p in &self.pinned {
            out.push_str(&format!("pinned={p}\n"));
        }
        for p in &self.banned {
            out.push_str(&format!("banned={p}\n"));
        }
        atomic_write(&dir.join(CONFIG_FILE), &out)
    }

    /// 修改单个键，返回可读结果（供 CLI `--set` 使用）。
    pub fn set(&mut self, key: &str, val: &str) -> Result<(), String> {
        match key {
            "auto_popup" | "motion" => {
                let on = parse_bool(val);
                if key == "auto_popup" {
                    self.auto_popup = on;
                } else {
                    self.motion = on;
                }
            }
            "max_items" => {
                let n = val
                    .parse::<usize>()
                    .map_err(|_| "max_items 需为 3–20 的整数".to_string())?;
                self.max_items = n.clamp(3, 20);
            }
            "collapse_ms" => {
                let n = val
                    .parse::<u32>()
                    .map_err(|_| "collapse_ms 需为 5000–60000 的毫秒数".to_string())?;
                self.collapse_ms = n.clamp(5_000, 60_000);
            }
            "pill_hide_secs" => {
                let n = val
                    .parse::<u32>()
                    .map_err(|_| "pill_hide_secs 需为 0–300 的秒数（0 = 关闭）".to_string())?;
                self.pill_hide_secs = n.clamp(0, 300);
            }
            _ => {
                return Err(format!(
                    "未知配置项：{key}（可用：auto_popup / motion / max_items / collapse_ms / pill_hide_secs）"
                ));
            }
        }
        self.save()
            .then_some(())
            .ok_or_else(|| "写入配置失败".to_string())
    }
}

fn parse_bool(s: &str) -> bool {
    matches!(s.to_ascii_lowercase().as_str(), "true" | "1" | "on" | "yes")
}

/// 点击频次统计：`path -> (次数, 最后使用秒)`。
#[derive(Debug, Clone, Default)]
pub struct UsageStore {
    pub entries: HashMap<String, (u32, u64)>,
}

impl UsageStore {
    pub fn load() -> Self {
        let mut store = Self::default();
        let Some(text) = data_dir().and_then(|d| fs::read_to_string(d.join(USAGE_FILE)).ok())
        else {
            return store;
        };
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            // 格式：次数<TAB>最后使用秒<TAB>路径
            let mut parts = line.splitn(3, '\t');
            let (Some(c), Some(t), Some(p)) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            if let (Ok(count), Ok(last)) = (c.parse::<u32>(), t.parse::<u64>()) {
                store.entries.insert(p.to_string(), (count, last));
            }
        }
        store.prune();
        store
    }

    pub fn save(&self) -> bool {
        let Some(dir) = data_dir() else {
            return false;
        };
        let mut lines = vec!["# 次数\t最后使用秒\t路径".to_string()];
        for (path, (count, last)) in &self.entries {
            lines.push(format!("{count}\t{last}\t{path}"));
        }
        atomic_write(&dir.join(USAGE_FILE), &lines.join("\n"))
    }

    /// 一次有效点击跳转后记 +1。
    pub fn record(&mut self, path: &str) {
        let now = now_secs();
        let entry = self.entries.entry(path.to_string()).or_insert((0, now));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = now;
        self.prune();
        let _ = self.save();
    }

    /// 频次 × 7 天半衰得分：高频优先，但旧记录自然衰减。
    pub fn score(&self, path: &str, now: u64) -> f64 {
        let Some((count, last)) = self.entries.get(path) else {
            return 0.0;
        };
        let days = now.saturating_sub(*last) as f64 / 86_400.0;
        (*count as f64) * 0.5_f64.powf(days / HALF_LIFE_DAYS)
    }

    /// 清理 60 天未用项，并限制总条目数，防止文件无限膨胀。
    fn prune(&mut self) {
        let now = now_secs();
        let ttl = USAGE_TTL_DAYS * 86_400;
        self.entries
            .retain(|_, (_, last)| now.saturating_sub(*last) < ttl);
        if self.entries.len() <= USAGE_MAX_ENTRIES {
            return;
        }
        let mut ranked: Vec<(String, f64)> = self
            .entries
            .keys()
            .map(|p| (p.clone(), self.score(p, now)))
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        let keep: Vec<String> = ranked
            .into_iter()
            .take(USAGE_MAX_ENTRIES)
            .map(|x| x.0)
            .collect();
        self.entries.retain(|k, _| keep.contains(k));
    }
}
