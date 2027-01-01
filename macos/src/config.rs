//! 配置：`~/Library/Application Support/RecentFolderDock/config.json`
//!
//! 铁律 T5：每次入口现读磁盘（不缓存），CLI 改了立即生效。
//! 原子写：先写 `config.json.tmp` 再 rename。损坏的 config 重命名为 `config.json.bad-<ts>` 并以默认值启动。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Pinned {
    pub path: String,
    #[serde(default)]
    pub order: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    pub enabled: bool,
    pub auto_popup: bool,
    pub auto_popup_apps_off: Vec<String>,
    pub launch_at_login: bool,
    pub hotkey: String,
    pub max_items: usize,
    pub collapse_after_ms: u64,
    pub capsule_hide_after_ms: u64,
    pub panel_width: f64,
    pub theme: String,
    pub confirm_clipboard_fallback: bool,
    pub pinned: Vec<Pinned>,
    pub banned: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            version: 1,
            enabled: true,
            auto_popup: true,
            auto_popup_apps_off: Vec::new(),
            launch_at_login: false,
            hotkey: "ctrl+alt+f".to_string(),
            max_items: 15,
            collapse_after_ms: 4000,
            capsule_hide_after_ms: 30000,
            panel_width: 340.0,
            theme: "auto".to_string(),
            confirm_clipboard_fallback: true,
            pinned: Vec::new(),
            banned: Vec::new(),
        }
    }
}

impl Config {
    /// 规整非法值（不报错，静默修正并保持可用）。
    pub fn sanitized(mut self) -> Self {
        self.version = 1;
        if self.max_items < 8 || self.max_items > 15 {
            self.max_items = self.max_items.clamp(8, 15);
        }
        if !self.panel_width.is_finite() {
            self.panel_width = 340.0;
        }
        self.panel_width = self.panel_width.clamp(300.0, 420.0);
        if self.hotkey.trim().is_empty() {
            self.hotkey = "ctrl+alt+f".to_string();
        }
        if !matches!(self.theme.as_str(), "auto" | "light" | "dark") {
            self.theme = "auto".to_string();
        }
        // pinned 按 order 稳定排序
        let mut pinned = self.pinned.clone();
        pinned.sort_by_key(|p| p.order);
        self.pinned = pinned;
        self
    }

    pub fn get_hotkey(&self) -> Option<crate::mac::hotkey::HotkeySpec> {
        #[cfg(target_os = "macos")]
        {
            crate::mac::hotkey::HotkeySpec::parse(&self.hotkey)
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }
}

/// 数据目录：`RFD_DATA_DIR` 可覆盖（测试用）。
pub fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("RFD_DATA_DIR") {
        if !d.is_empty() {
            return PathBuf::from(d);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join("Library/Application Support/RecentFolderDock")
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn state_path() -> PathBuf {
    data_dir().join("state.json")
}

pub fn logs_dir() -> PathBuf {
    data_dir().join("logs")
}

pub fn lock_path() -> PathBuf {
    data_dir().join("instance.lock")
}

/// 原子写文件（tmp + rename，同目录保证同一文件系统）。
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("dat")
    ));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

impl Config {
    /// 现读磁盘；文件不存在返回默认值；损坏则备份为 `.bad-<ts>` 并返回默认值。
    pub fn load() -> Config {
        Self::load_from(&config_path())
    }

    pub fn load_from(path: &Path) -> Config {
        match std::fs::read(path) {
            Ok(bytes) => match serde_json::from_slice::<Config>(&bytes) {
                Ok(c) => c.sanitized(),
                Err(e) => {
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let bad = path.with_extension(format!("json.bad-{ts}"));
                    let _ = std::fs::rename(path, &bad);
                    crate::log::warn(
                        "config",
                        &format!(
                            "config 损坏（{e}），已备份为 {} 并使用默认值",
                            bad.display()
                        ),
                    );
                    Config::default()
                }
            },
            Err(_) => Config::default(),
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&config_path())
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        let s = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        atomic_write(path, s.as_bytes())
    }

    /// `--set key=value` 写入（返回修改后的 config；未知键/非法值报错不改）。
    pub fn set_key(&mut self, key: &str, value: &str) -> Result<(), String> {
        let invalid =
            |k: &str, v: &str, expect: &str| Err(format!("{k} 的值 {v:?} 非法，期望 {expect}"));
        match key {
            "enabled" | "auto_popup" | "launch_at_login" | "confirm_clipboard_fallback" => {
                let b = parse_bool(value)
                    .ok_or_else(|| format!("{key} 的值 {value:?} 非法，期望 true/false"))?;
                match key {
                    "enabled" => self.enabled = b,
                    "auto_popup" => self.auto_popup = b,
                    "launch_at_login" => self.launch_at_login = b,
                    _ => self.confirm_clipboard_fallback = b,
                }
            }
            "auto_popup_apps_off" => {
                self.auto_popup_apps_off = value
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            "hotkey" => {
                let v = value.trim();
                if crate::mac::hotkey::HotkeySpec::parse(v).is_none() {
                    return invalid("hotkey", value, "形如 ctrl+alt+f");
                }
                self.hotkey = v.to_string();
            }
            "max_items" => {
                let n: usize = value
                    .parse()
                    .map_err(|_| format!("max_items 的值 {value:?} 非法，期望整数 8..15"))?;
                if !(8..=15).contains(&n) {
                    return invalid("max_items", value, "8..15");
                }
                self.max_items = n;
            }
            "collapse_after_ms" => {
                self.collapse_after_ms = value
                    .parse()
                    .map_err(|_| format!("collapse_after_ms 的值 {value:?} 非法，期望非负整数"))?;
            }
            "capsule_hide_after_ms" => {
                self.capsule_hide_after_ms = value.parse().map_err(|_| {
                    format!("capsule_hide_after_ms 的值 {value:?} 非法，期望非负整数")
                })?;
            }
            "panel_width" => {
                let w: f64 = value
                    .parse()
                    .map_err(|_| format!("panel_width 的值 {value:?} 非法，期望数字"))?;
                if !(300.0..=420.0).contains(&w) {
                    return invalid("panel_width", value, "300..420");
                }
                self.panel_width = w;
            }
            "theme" => {
                if !matches!(value, "auto" | "light" | "dark") {
                    return invalid("theme", value, "auto/light/dark");
                }
                self.theme = value.to_string();
            }
            _ => return Err(format!("未知配置项 {key:?}")),
        }
        Ok(())
    }

    /// 增删置顶（归一化后比对，重复幂等）。
    pub fn pin(&mut self, path: &str) {
        let key = crate::sources::normalize_key(path);
        if self
            .pinned
            .iter()
            .any(|p| crate::sources::normalize_key(&p.path) == key)
        {
            return;
        }
        let order = self
            .pinned
            .iter()
            .map(|p| p.order)
            .max()
            .map(|m| m + 1)
            .unwrap_or(0);
        self.pinned.push(Pinned {
            path: path.to_string(),
            order,
        });
    }

    pub fn unpin(&mut self, path: &str) {
        let key = crate::sources::normalize_key(path);
        self.pinned
            .retain(|p| crate::sources::normalize_key(&p.path) != key);
    }

    pub fn ban(&mut self, path: &str) {
        let key = crate::sources::normalize_key(path);
        if self
            .banned
            .iter()
            .any(|p| crate::sources::normalize_key(p) == key)
        {
            return;
        }
        self.banned.push(path.to_string());
    }

    pub fn unban(&mut self, path: &str) {
        let key = crate::sources::normalize_key(path);
        self.banned
            .retain(|p| crate::sources::normalize_key(p) != key);
    }

    pub fn is_banned(&self, path: &str) -> bool {
        let key = crate::sources::normalize_key(path);
        self.banned
            .iter()
            .any(|p| crate::sources::normalize_key(p) == key)
    }
}

pub fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let c = Config::default();
        assert_eq!(c.max_items, 15);
        assert_eq!(c.panel_width, 340.0);
        assert_eq!(c.hotkey, "ctrl+alt+f");
    }

    #[test]
    fn sanitize_clamps() {
        let c = Config {
            max_items: 100,
            panel_width: 9999.0,
            theme: "neon".into(),
            hotkey: " ".into(),
            ..Config::default()
        };
        let c = c.sanitized();
        assert_eq!(c.max_items, 15);
        assert_eq!(c.panel_width, 420.0);
        assert_eq!(c.theme, "auto");
        assert_eq!(c.hotkey, "ctrl+alt+f");
    }

    #[test]
    fn set_key_validation() {
        let mut c = Config::default();
        assert!(c.set_key("max_items", "10").is_ok());
        assert_eq!(c.max_items, 10);
        assert!(c.set_key("max_items", "99").is_err());
        assert_eq!(c.max_items, 10);
        assert!(c.set_key("auto_popup", "false").is_ok());
        assert!(!c.auto_popup);
        assert!(c.set_key("nope", "1").is_err());
        assert!(c.set_key("theme", "weird").is_err());
        assert!(c.set_key("hotkey", "ctrl+alt+f").is_ok());
        assert!(c.set_key("collapse_after_ms", "0").is_ok());
    }

    #[test]
    fn pin_ban_idempotent() {
        let mut c = Config::default();
        c.pin("/tmp/a/");
        c.pin("/tmp/a");
        assert_eq!(c.pinned.len(), 1);
        c.unpin("/tmp/a");
        assert!(c.pinned.is_empty());
        c.ban("/tmp/b");
        c.ban("/tmp/b/");
        assert_eq!(c.banned.len(), 1);
        assert!(c.is_banned("/tmp/b"));
        c.unban("/tmp/b/");
        assert!(!c.is_banned("/tmp/b"));
    }

    #[test]
    fn corrupt_config_backs_up() {
        let dir = std::env::temp_dir().join(format!("rfd-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.json");
        std::fs::write(&p, b"{not json").unwrap();
        let c = Config::load_from(&p);
        assert_eq!(c.max_items, 15);
        assert!(!p.exists());
        let bad = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().contains("bad-"));
        assert!(bad);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("rfd-test-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.json");
        let mut c = Config {
            max_items: 12,
            ..Config::default()
        };
        c.pin("/tmp/x");
        c.save_to(&p).unwrap();
        let got = Config::load_from(&p);
        assert_eq!(got.max_items, 12);
        assert_eq!(got.pinned.len(), 1);
        assert_eq!(got.pinned[0].path, "/tmp/x");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
