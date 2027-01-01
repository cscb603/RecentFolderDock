//! 日志：`~/Library/Application Support/RecentFolderDock/logs/rfd.log`（JSON Lines，1MB 轮转 1 份）。
//! `RFD_LOG=debug` 时输出 debug 级别。

use serde_json::{json, Value};
use std::io::Write;
use std::sync::Mutex;

static LOG_LOCK: Mutex<()> = Mutex::new(());
const MAX_BYTES: u64 = 1024 * 1024;

fn debug_enabled() -> bool {
    std::env::var("RFD_LOG")
        .map(|v| v.eq_ignore_ascii_case("debug"))
        .unwrap_or(false)
}

pub fn log_path() -> std::path::PathBuf {
    crate::config::logs_dir().join("rfd.log")
}

fn write_line(lvl: &str, ev: &str, msg: &str, extra: Option<Value>) {
    if lvl == "debug" && !debug_enabled() {
        return;
    }
    let _g = match LOG_LOCK.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let dir = crate::config::logs_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("rfd.log");
    // 轮转：超过 1MB 就把当前文件改名为 rfd.log.1（覆盖旧备份）
    if let Ok(md) = std::fs::metadata(&path) {
        if md.len() >= MAX_BYTES {
            let _ = std::fs::rename(&path, dir.join("rfd.log.1"));
        }
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut obj = json!({"ts": ts, "lvl": lvl, "ev": ev, "msg": msg});
    if let (Some(map), Some(Value::Object(m))) = (obj.as_object_mut(), extra) {
        for (k, v) in m {
            map.insert(k, v);
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{obj}");
    }
}

pub fn info(ev: &str, msg: &str) {
    write_line("info", ev, msg, None);
}

pub fn info_extra(ev: &str, msg: &str, extra: Value) {
    write_line("info", ev, msg, Some(extra));
}

pub fn warn(ev: &str, msg: &str) {
    write_line("warn", ev, msg, None);
}

pub fn warn_extra(ev: &str, msg: &str, extra: Value) {
    write_line("warn", ev, msg, Some(extra));
}

pub fn debug(ev: &str, msg: &str) {
    write_line("debug", ev, msg, None);
}

pub fn debug_extra(ev: &str, msg: &str, extra: Value) {
    write_line("debug", ev, msg, Some(extra));
}

/// 读最近 n 行（`--check` 用）。
pub fn tail_lines(n: usize) -> Vec<String> {
    let p = log_path();
    let Ok(text) = std::fs::read_to_string(&p) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].iter().map(|s| s.to_string()).collect()
}
