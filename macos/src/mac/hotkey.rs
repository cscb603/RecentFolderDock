//! 全局热键（global-hotkey 0.11 / Carbon RegisterEventHotKey）。
//! 默认 `ctrl+alt+f`；解析失败或不合法 → 回退默认并记日志。

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotkeySpec {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
    pub key: String,
}

impl HotkeySpec {
    /// 解析形如 `ctrl+alt+f` / `ctrl+shift+space` 的字符串。
    /// 必须至少有一个修饰键 + 一个合法主键，否则视为非法。
    pub fn parse(s: &str) -> Option<HotkeySpec> {
        let parts: Vec<&str> = s
            .split('+')
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() < 2 {
            return None;
        }
        let key = parts[parts.len() - 1].to_ascii_lowercase();
        let mut spec = HotkeySpec {
            ctrl: false,
            alt: false,
            shift: false,
            meta: false,
            key,
        };
        for m in &parts[..parts.len() - 1] {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => spec.ctrl = true,
                "alt" | "opt" | "option" => spec.alt = true,
                "shift" => spec.shift = true,
                "cmd" | "command" | "meta" | "super" => spec.meta = true,
                _ => return None,
            }
        }
        if !(spec.ctrl || spec.alt || spec.shift || spec.meta) {
            return None;
        }
        // 主键合法性：交给 global-hotkey 的解析器验证
        spec.to_hotkey()?;
        Some(spec)
    }

    pub fn modifiers(&self) -> Modifiers {
        let mut m = Modifiers::empty();
        if self.ctrl {
            m |= Modifiers::CONTROL;
        }
        if self.alt {
            m |= Modifiers::ALT;
        }
        if self.shift {
            m |= Modifiers::SHIFT;
        }
        if self.meta {
            m |= Modifiers::META;
        }
        m
    }

    pub fn to_hotkey(&self) -> Option<HotKey> {
        // 先拿 Code
        let code: Code = {
            let upper = self.key.to_ascii_uppercase();
            // 单字符直接给字母/数字形式；其余用 global-hotkey 内部 parse_key 的命名
            let token = match upper.as_str() {
                " " => "SPACE".to_string(),
                s if s.chars().count() == 1 => s.to_string(),
                s => s.to_string(),
            };
            // 构造临时 HotKey 字符串交给解析器（必然带修饰键）
            let mut s = String::from("ctrl+");
            s.push_str(&token);
            let hk: HotKey = s.parse().ok()?;
            hk.key
        };
        Some(HotKey::new(Some(self.modifiers()), code))
    }

    pub fn canonical(&self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("ctrl");
        }
        if self.alt {
            parts.push("alt");
        }
        if self.shift {
            parts.push("shift");
        }
        if self.meta {
            parts.push("cmd");
        }
        parts.push(&self.key);
        parts.join("+")
    }
}

pub struct HotkeyHandle {
    manager: GlobalHotKeyManager,
    hotkey: HotKey,
}

impl HotkeyHandle {
    pub fn register(spec: &HotkeySpec) -> Result<HotkeyHandle, String> {
        let hk = spec.to_hotkey().ok_or_else(|| "热键无法解析".to_string())?;
        let manager =
            GlobalHotKeyManager::new().map_err(|e| format!("初始化热键管理器失败: {e}"))?;
        manager
            .register(hk)
            .map_err(|e| format!("注册热键失败: {e}"))?;
        Ok(HotkeyHandle {
            manager,
            hotkey: hk,
        })
    }

    pub fn id(&self) -> u32 {
        self.hotkey.id()
    }
}

impl Drop for HotkeyHandle {
    fn drop(&mut self) {
        let _ = self.manager.unregister(self.hotkey);
    }
}

/// 试用注册后立即注销（`--check` 用）。
pub fn test_register(spec: &HotkeySpec) -> Result<(), String> {
    let h = HotkeyHandle::register(spec)?;
    drop(h);
    Ok(())
}

/// 创建主热键并返回 (handle, id)；事件通过 `GlobalHotKeyEvent::receiver()` 轮询。
pub fn register(spec: &HotkeySpec) -> Result<HotkeyHandle, String> {
    HotkeyHandle::register(spec)
}

/// 从 receiver 取当前所有事件（非阻塞）。
pub fn poll_events() -> Vec<(u32, bool)> {
    let rx = GlobalHotKeyEvent::receiver();
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push((ev.id(), ev.state() == HotKeyState::Pressed));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_default() {
        let s = HotkeySpec::parse("ctrl+alt+f").unwrap();
        assert!(s.ctrl && s.alt && !s.shift && !s.meta);
        assert_eq!(s.key, "f");
        let hk = s.to_hotkey().unwrap();
        assert!(hk.mods.contains(Modifiers::CONTROL));
        assert!(hk.mods.contains(Modifiers::ALT));
        assert_eq!(hk.key, Code::KeyF);
    }

    #[test]
    fn reject_invalid() {
        assert!(HotkeySpec::parse("f").is_none(), "无修饰键");
        assert!(HotkeySpec::parse("").is_none());
        assert!(HotkeySpec::parse("ctrl+").is_none());
        assert!(HotkeySpec::parse("bogus+a").is_none());
        assert!(HotkeySpec::parse("ctrl+alt+notakey").is_none());
    }

    #[test]
    fn parse_variants() {
        let s = HotkeySpec::parse("shift+cmd+space").unwrap();
        assert!(s.shift && s.meta && !s.ctrl);
        assert_eq!(s.to_hotkey().unwrap().key, Code::Space);
        assert_eq!(s.canonical(), "shift+cmd+space");
        let s2 = HotkeySpec::parse("ctrl+alt+f2").unwrap();
        assert_eq!(s2.to_hotkey().unwrap().key, Code::F2);
    }
}
