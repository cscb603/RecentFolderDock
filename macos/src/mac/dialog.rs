//! 对话框发现：CGWindowList 最前 layer-0 窗口 + 前台 App 信息。
//!
//! 判定两层：
//! 1) 最前 layer-0 窗口 owner 是系统进程 `openAndSavePanelService` → 系统文件对话框；
//! 2) Electron 等宿主（如 WorkBuddy）的 NSOpenPanel 窗口归宿主进程所有，标题为
//!    「打开 / 选取 / Open / Choose」且明显小于主屏 → 同样按文件选择对话框处理。
//!
//! 其 bounds 即对话框几何（WindowServer 坐标：主屏左上原点，y 向下）。

use super::cf::*;
use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use std::ffi::c_void;
use std::ptr;

type CGWindowListOption = u32;
const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: CGWindowListOption = 1;
const K_CG_NULL_WINDOW_ID: u32 = 0;

#[repr(C)]
struct CgPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
struct CgSize {
    width: f64,
    height: f64,
}

#[repr(C)]
struct CgRect {
    origin: CgPoint,
    size: CgSize,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGWindowListCopyWindowInfo(option: CGWindowListOption, relative_to_window: u32)
        -> CFTypeRef;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(display: u32) -> CgRect;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WsRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DialogInfo {
    pub host_pid: i32,
    pub host_bundle: String,
    pub host_name: String,
    pub service_pid: i32,
    pub bounds: WsRect,
    /// 进程路径（诊断用）
    pub service_name: String,
    /// 窗口标题（如「打开」）
    pub title: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WinInfo {
    pub owner: String,
    pub pid: i32,
    pub layer: i64,
    pub bounds: WsRect,
    pub number: i64,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrontApp {
    pub pid: i32,
    pub bundle: String,
    pub name: String,
    pub exe_path: String,
}

pub fn frontmost_app() -> Option<FrontApp> {
    let ws = NSWorkspace::sharedWorkspace();
    let app = ws.frontmostApplication()?;
    let pid = app.processIdentifier();
    let bundle = app
        .bundleIdentifier()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let name = app
        .localizedName()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let exe_path = {
        app.executableURL()
            .and_then(|u| u.path())
            .map(|p| p.to_string())
            .unwrap_or_default()
    };
    Some(FrontApp {
        pid,
        bundle,
        name,
        exe_path,
    })
}

pub fn frontmost_pid() -> Option<i32> {
    frontmost_app().map(|f| f.pid)
}

pub fn app_info_of(pid: i32) -> Option<FrontApp> {
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    Some(FrontApp {
        pid,
        bundle: app
            .bundleIdentifier()
            .map(|s| s.to_string())
            .unwrap_or_default(),
        name: app
            .localizedName()
            .map(|s| s.to_string())
            .unwrap_or_default(),
        exe_path: app
            .executableURL()
            .and_then(|u| u.path())
            .map(|p| p.to_string())
            .unwrap_or_default(),
    })
}

/// 最前 layer-0 普通窗口（排除自身浮窗）的 pid。
/// 浮窗可能让 NSWorkspace.frontmostApplication 变成自己，此时必须看窗口栈。
pub fn effective_frontmost_pid() -> Option<i32> {
    let self_pid = std::process::id() as i32;
    unsafe {
        let owned = OwnedCf::new(CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY,
            K_CG_NULL_WINDOW_ID,
        ))?;
        if CFGetTypeID(owned.as_ptr()) != CFArrayGetTypeID() {
            return None;
        }
        let arr = owned.as_ptr() as CFArrayRef;
        let n = CFArrayGetCount(arr);
        for i in 0..n {
            let d = CFArrayGetValueAtIndex(arr, i) as CFDictionaryRef;
            if d.is_null() {
                continue;
            }
            if dict_i64(d, "kCGWindowLayer").unwrap_or(0) != 0 {
                continue;
            }
            if dict_f64(d, "kCGWindowAlpha").unwrap_or(1.0) <= 0.01 {
                continue;
            }
            let b = match dict_bounds(d) {
                Some(b) if b.w >= 120.0 && b.h >= 80.0 => b,
                _ => continue,
            };
            let pid = dict_i64(d, "kCGWindowOwnerPID").unwrap_or(0) as i32;
            if pid != self_pid && b.w > 0.0 {
                return Some(pid);
            }
        }
    }
    None
}

/// 列出当前 on-screen 的 layer-0 窗口（诊断/探针用）。
pub fn list_layer0_windows(limit: usize) -> Vec<WinInfo> {
    let mut out = Vec::new();
    unsafe {
        let Some(owned) = OwnedCf::new(CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY,
            K_CG_NULL_WINDOW_ID,
        )) else {
            return out;
        };
        if CFGetTypeID(owned.as_ptr()) != CFArrayGetTypeID() {
            return out;
        }
        let arr = owned.as_ptr() as CFArrayRef;
        let n = CFArrayGetCount(arr);
        for i in 0..n {
            if out.len() >= limit {
                break;
            }
            let d = CFArrayGetValueAtIndex(arr, i) as CFDictionaryRef;
            if d.is_null() {
                continue;
            }
            let layer = dict_i64(d, "kCGWindowLayer").unwrap_or(0);
            if layer != 0 {
                continue;
            }
            let alpha = dict_f64(d, "kCGWindowAlpha").unwrap_or(1.0);
            if alpha <= 0.01 {
                continue;
            }
            let b = dict_bounds(d).unwrap_or(WsRect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            });
            if b.w < 120.0 || b.h < 80.0 {
                continue;
            }
            out.push(WinInfo {
                owner: dict_string(d, "kCGWindowOwnerName").unwrap_or_default(),
                pid: dict_i64(d, "kCGWindowOwnerPID").unwrap_or(0) as i32,
                layer,
                bounds: b,
                number: dict_i64(d, "kCGWindowNumber").unwrap_or(0),
                title: dict_string(d, "kCGWindowName").unwrap_or_default(),
            });
        }
    }
    out
}

fn is_panel_service(pid: i32, owner_name: &str) -> bool {
    let compact: String = owner_name
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_' && *c != '-')
        .collect::<String>()
        .to_lowercase();
    if compact.contains("openandsavepanel") {
        return true;
    }
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
        if let Some(url) = app.executableURL() {
            if let Some(p) = url.path() {
                let lp = p.to_string().to_lowercase();
                return lp.contains("openandsavepanel");
            }
        }
    }
    false
}

/// NSOpenPanel / NSSavePanel 的窗口标题白名单（中/英）。
/// 实测 Electron（WorkBuddy）的「添加本地文件」窗口 owner 是宿主自己、标题为「打开」。
fn is_file_panel_title(title: &str) -> bool {
    let t = title.trim().to_lowercase();
    const EXACT: &[&str] = &[
        "打开",
        "选取",
        "选择",
        "选择文件",
        "选择文件夹",
        "上传",
        "添加文件",
        "存储",
        "保存",
        "open",
        "choose",
        "select",
        "select file",
        "select folder",
        "upload",
        "save",
    ];
    EXACT.contains(&t.as_str())
        || t.starts_with("打开 ")
        || t.starts_with("选取 ")
        || t.starts_with("open ")
        || t.starts_with("choose ")
}

fn main_screen_size() -> (f64, f64) {
    // 用 CoreGraphics 而不是 NSScreen：不依赖 AppKit 事件循环/主线程状态
    unsafe {
        let r = CGDisplayBounds(CGMainDisplayID());
        if r.size.width > 0.0 && r.size.height > 0.0 {
            return (r.size.width, r.size.height);
        }
    }
    (1440.0, 900.0)
}

/// 当前是否有文件选择/打开对话框在最前；返回宿主 App 与对话框几何。
/// 不看 NSWorkspace.frontmostApplication（浮窗可能让它变成自己），只认窗口栈。
/// 在前 12 个可见 layer-0 窗口里找文件面板：同进程内主窗口/面板的 CGWindowList 次序可能变化。
/// 明显不是文件选择器的窗口标题（仅在标题可见时用来排误判）。
fn is_non_file_title(title: &str) -> bool {
    let t = title.trim().to_lowercase();
    const BAD: &[&str] = &[
        "设置",
        "偏好",
        "关于",
        "帮助",
        "搜索",
        "系统设置",
        "登录",
        "警告",
        "错误",
        "settings",
        "preferences",
        "about",
        "help",
        "search",
        "sign in",
    ];
    BAD.iter().any(|k| t.contains(k))
}

pub fn probe_dialog() -> Option<DialogInfo> {
    let self_pid = std::process::id() as i32;
    let focus_pid = effective_frontmost_pid();
    let (sw, sh) = main_screen_size();
    let mut wins: Vec<(i32, String, String, WsRect)> = Vec::new();
    unsafe {
        let owned = OwnedCf::new(CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY,
            K_CG_NULL_WINDOW_ID,
        ))?;
        if CFGetTypeID(owned.as_ptr()) != CFArrayGetTypeID() {
            return None;
        }
        let arr = owned.as_ptr() as CFArrayRef;
        let n = CFArrayGetCount(arr).min(16);
        for i in 0..n {
            let d = CFArrayGetValueAtIndex(arr, i) as CFDictionaryRef;
            if d.is_null() {
                continue;
            }
            if dict_i64(d, "kCGWindowLayer").unwrap_or(0) != 0 {
                continue;
            }
            if dict_f64(d, "kCGWindowAlpha").unwrap_or(1.0) <= 0.01 {
                continue;
            }
            let b = match dict_bounds(d) {
                Some(b) if b.w >= 120.0 && b.h >= 80.0 => b,
                _ => continue,
            };
            let pid = dict_i64(d, "kCGWindowOwnerPID").unwrap_or(0) as i32;
            if pid == self_pid {
                continue;
            }
            wins.push((
                pid,
                dict_string(d, "kCGWindowOwnerName").unwrap_or_default(),
                dict_string(d, "kCGWindowName").unwrap_or_default(),
                b,
            ));
        }
    }
    // 每个进程最大的 layer-0 窗口面积，用来识别「模态子窗口」
    let mut max_area: std::collections::HashMap<i32, f64> = std::collections::HashMap::new();
    for (pid, _, _, b) in &wins {
        let area = b.w * b.h;
        max_area
            .entry(*pid)
            .and_modify(|m| *m = (*m).max(area))
            .or_insert(area);
    }
    for (pid, owner, title, b) in wins {
        if Some(pid) != focus_pid {
            continue;
        }
        let is_panel = is_panel_service(pid, &owner);
        // 关键：未授权「屏幕录制」时 kCGWindowName 为空，不能只靠标题白名单。
        // 前台 App 的「明显小于主窗口的模态子窗口」+ 未命中非文件标题黑名单 → 视为文件对话框。
        let main_area = max_area.get(&pid).copied().unwrap_or(0.0);
        let is_modal_child = b.w >= 320.0
            && b.h >= 200.0
            && b.w <= sw - 120.0
            && b.h <= sh - 100.0
            && main_area > 0.0
            && b.w * b.h <= main_area * 0.65
            && !is_non_file_title(&title);
        let title_hit = is_file_panel_title(&title)
            && b.w >= 320.0
            && b.h >= 200.0
            && b.w <= sw - 80.0
            && b.h <= sh - 80.0;
        if !is_panel && !title_hit && !is_modal_child {
            continue;
        }
        let host = frontmost_app()
            .filter(|f| f.pid == pid)
            .or_else(|| app_info_of(pid))?;
        return Some(DialogInfo {
            host_pid: host.pid,
            host_bundle: host.bundle,
            host_name: host.name,
            service_pid: pid,
            bounds: b,
            service_name: owner,
            title,
        });
    }
    None
}

/// 宿主 App 是否仍有自己的窗口在最上（canType 检查：没有别的 App 浮窗盖住）。
pub fn host_still_on_top(host_pid: i32, service_pid: i32) -> bool {
    unsafe {
        let Some(owned) = OwnedCf::new(CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY,
            K_CG_NULL_WINDOW_ID,
        )) else {
            return false;
        };
        if CFGetTypeID(owned.as_ptr()) != CFArrayGetTypeID() {
            return false;
        }
        let arr = owned.as_ptr() as CFArrayRef;
        let n = CFArrayGetCount(arr);
        for i in 0..n {
            let d = CFArrayGetValueAtIndex(arr, i) as CFDictionaryRef;
            if d.is_null() {
                continue;
            }
            let layer = dict_i64(d, "kCGWindowLayer").unwrap_or(0);
            if layer != 0 {
                continue;
            }
            let alpha = dict_f64(d, "kCGWindowAlpha").unwrap_or(1.0);
            if alpha <= 0.01 {
                continue;
            }
            let b = dict_bounds(d).unwrap_or(WsRect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            });
            if b.w < 120.0 || b.h < 80.0 {
                continue;
            }
            let pid = dict_i64(d, "kCGWindowOwnerPID").unwrap_or(0) as i32;
            // 最上层的普通窗口是宿主 App 或它的对话框服务 → OK
            return pid == host_pid || pid == service_pid;
        }
        false
    }
}

// ---------------------------------------------------------------------------
// 字典读取辅助
// ---------------------------------------------------------------------------

unsafe fn dict_get(d: CFDictionaryRef, key: &str) -> CFTypeRef {
    let Some(k) = cf_string(key) else {
        return ptr::null();
    };
    CFDictionaryGetValue(d, k.as_ptr())
}

unsafe fn dict_string(d: CFDictionaryRef, key: &str) -> Option<String> {
    cf_to_string(dict_get(d, key))
}

unsafe fn dict_i64(d: CFDictionaryRef, key: &str) -> Option<i64> {
    cf_to_i64(dict_get(d, key))
}

unsafe fn dict_f64(d: CFDictionaryRef, key: &str) -> Option<f64> {
    cf_to_f64(dict_get(d, key))
}

unsafe fn dict_bounds(d: CFDictionaryRef) -> Option<WsRect> {
    let b = dict_get(d, "kCGWindowBounds");
    if b.is_null() || CFGetTypeID(b) != CFDictionaryGetTypeID() {
        return None;
    }
    let bd = b as CFDictionaryRef;
    let x = dict_f64(bd, "X")?;
    let y = dict_f64(bd, "Y")?;
    let w = dict_f64(bd, "Width")?;
    let h = dict_f64(bd, "Height")?;
    Some(WsRect { x, y, w, h })
}

#[allow(dead_code)]
pub fn rect_center(r: WsRect) -> (f64, f64) {
    (r.x + r.w / 2.0, r.y + r.h / 2.0)
}

#[allow(dead_code)]
pub fn dummy_void(_: *const c_void) {}
