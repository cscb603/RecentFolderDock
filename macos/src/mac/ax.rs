//! 辅助功能（AX）封装 + Go to Folder 跳转状态机。
//!
//! 参考实现思路（未复制代码）：Hopsheet Jumper / Peekaboo DialogService+FileDialogNavigation。
//! 全部为原始 FFI（ApplicationServices + CoreGraphics），线程铁律：只在 AX Worker 线程调用。

use super::cf::*;
use super::dialog;
use objc2_app_kit::NSRunningApplication;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

type AXError = i32;
type AXUIElementRef = CFTypeRef;
type CGEventRef = *mut c_void;
type CGEventSourceRef = *mut c_void;

const K_AX_ERROR_SUCCESS: AXError = 0;

// CoreGraphics 键码（ANSI 布局）
const KVK_ANSI_A: u16 = 0;
const KVK_ANSI_G: u16 = 5;
const KVK_RETURN: u16 = 36;
const KVK_ESCAPE: u16 = 53;

const CG_FLAG_MASK_SHIFT: u64 = 1 << 17;
const CG_FLAG_MASK_COMMAND: u64 = 1 << 20;
const CG_HID_EVENT_TAP: u32 = 0;
const CG_EVENT_SOURCE_STATE_HID: i32 = 1;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementGetTypeID() -> usize;
    fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout: f32) -> AXError;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFTypeRef,
        value: CFTypeRef,
    ) -> AXError;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventCreateKeyboardEvent(
        source: CGEventSourceRef,
        virtual_key: u16,
        key_down: bool,
    ) -> CGEventRef;
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventKeyboardSetUnicodeString(event: CGEventRef, length: usize, string: *const u16);
    fn CGEventPost(tap: u32, event: CGEventRef);
    fn CGEventPostToPid(pid: i32, event: CGEventRef);
    fn CGEventSourceCreate(state_id: i32) -> CGEventSourceRef;
}

/// macOS 27.3 起，普通 App 的 AX 授权改为「按目标 App 授予」（系统与 App 保护覆盖），
/// 全局 `CGEventPost` 在部分授权下会被丢弃，只有 `CGEventPostToPid` 能送达已授权目标。
/// 非 0 时表示当前处于部分授权，按键投递到该 pid。
static PARTIAL_TARGET_PID: AtomicI32 = AtomicI32::new(0);

// AX 属性名（CFString）。这些常量在系统里就是固定字符串；不走 extern static 链接，
// 避免不同 SDK/系统版本对 `kAX*Attribute` 符号导出的差异（测试二进制曾因此链接失败）。
thread_local! {
    static AX_STRINGS: RefCell<HashMap<&'static str, OwnedCf>> = RefCell::new(HashMap::new());
}

fn axs(name: &'static str) -> CFStringRef {
    AX_STRINGS.with(|m| {
        let mut map = m.borrow_mut();
        if !map.contains_key(name) {
            if let Some(cf) = cf_string(name) {
                map.insert(name, cf);
            }
        }
        map.get(name).map(|o| o.as_ptr()).unwrap_or(ptr::null())
    })
}

const A_FOCUSED_UI: &str = "AXFocusedUIElement";
const A_ROLE: &str = "AXRole";
const A_SUBROLE: &str = "AXSubrole";
const A_IDENTIFIER: &str = "AXIdentifier";
const A_PARENT: &str = "AXParent";
const A_VALUE: &str = "AXValue";
const A_SELECTED_TEXT: &str = "AXSelectedText";
const A_TRUSTED_PROMPT: &str = "AXTrustedCheckOptionPrompt";

/// 从 dyld 运行时取 27.3 SDK 新增的 AX 常量（旧系统取不到则返回 None）。
fn ax_runtime_string(symbol: &'static str) -> Option<CFStringRef> {
    let c = std::ffi::CString::new(symbol).ok()?;
    let ptr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c.as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    let s = unsafe { *(ptr as *const CFStringRef) };
    if s.is_null() {
        None
    } else {
        Some(s)
    }
}

/// 授权判定。
///
/// - macOS 27.3 起：`target = Some(bundle_id)` 按目标 App 精确判断；`None` 询问整机授权（"*"）。
/// - 旧系统：常量不存在，回退 `AXIsProcessTrusted()`。
/// - 不缓存结果：用户随时可能在系统设置里改权限。
pub fn is_process_trusted_for(target_bundle: Option<&str>) -> bool {
    let Some(key) = ax_runtime_string("kAXTrustedCheckOptionTargetBundleIdentifier") else {
        return unsafe { AXIsProcessTrusted() };
    };
    let target = target_bundle.unwrap_or("*");
    let Some(val) = cf_string(target) else {
        return false;
    };
    let Some(dict) = cf_bool_dict(key, val.as_ptr()) else {
        return false;
    };
    unsafe { AXIsProcessTrustedWithOptions(dict.as_ptr() as CFDictionaryRef) }
}

/// 整机授权判定（27.3 上等价于查询 "*"）。
pub fn is_process_trusted() -> bool {
    is_process_trusted_for(None)
}

/// 旧系统的授权引导；27.3 上该 API 不再弹窗，实际引导走 `open_accessibility_settings()`。
pub fn prompt_trust() -> bool {
    unsafe {
        let Some(dict) = cf_bool_dict(axs(A_TRUSTED_PROMPT), kCFBooleanTrue) else {
            return false;
        };
        AXIsProcessTrustedWithOptions(dict.as_ptr() as CFDictionaryRef)
    }
}

/// 系统设置 → 隐私与安全性（27.3：普通 App 的控制权限在「系统与 App 保护覆盖」，
/// 辅助技术才在「无障碍」；旧系统在「辅助功能」）。
pub fn open_accessibility_settings() {
    // 27.3 实测：`Privacy_Accessibility` 落到「系统与 App 保护覆盖」（普通 App 控制权限）；
    // `Privacy_AccessibilityApps` 落到「无障碍」（辅助技术专用，普通 App 不在这里）。
    let urls = [
        "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Accessibility",
        "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension",
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
    ];
    let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
    for s in urls {
        if let Some(url) =
            objc2_foundation::NSURL::URLWithString(&objc2_foundation::NSString::from_str(s))
        {
            if ws.openURL(&url) {
                return;
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AxNode {
    pub role: String,
    pub identifier: String,
    pub subrole: String,
}

#[derive(Clone, Debug, Default)]
pub struct FocusProbe {
    pub trusted: bool,
    pub focused_role: String,
    pub focused_identifier: String,
    pub chain: Vec<AxNode>,
    pub dialog_found: bool,
    pub in_goto: bool,
    pub error: String,
}

struct Ctx {
    app: OwnedCf,
}

impl Ctx {
    fn new(pid: i32) -> Option<Ctx> {
        let raw = unsafe { AXUIElementCreateApplication(pid) };
        let app = OwnedCf::new(raw)?;
        unsafe {
            AXUIElementSetMessagingTimeout(app.as_ptr(), 0.3);
        }
        Some(Ctx { app })
    }

    fn copy_attr(&self, el: CFTypeRef, attr: CFStringRef) -> Result<OwnedCf, AXError> {
        let mut out: CFTypeRef = ptr::null();
        let err = unsafe { AXUIElementCopyAttributeValue(el, attr, &mut out) };
        if err == K_AX_ERROR_SUCCESS {
            match OwnedCf::new(out) {
                Some(o) => Ok(o),
                None => Err(-1),
            }
        } else {
            Err(err)
        }
    }

    fn string(&self, el: CFTypeRef, attr: CFStringRef) -> Option<String> {
        let v = self.copy_attr(el, attr).ok()?;
        unsafe { cf_to_string(v.as_ptr()) }
    }

    fn element(&self, el: CFTypeRef, attr: CFStringRef) -> Option<OwnedCf> {
        let v = self.copy_attr(el, attr).ok()?;
        let tid = unsafe { CFGetTypeID(v.as_ptr()) };
        if tid == unsafe { AXUIElementGetTypeID() } {
            Some(v)
        } else {
            None
        }
    }

    fn focused(&self) -> Option<OwnedCf> {
        self.element(self.app.as_ptr(), axs(A_FOCUSED_UI))
    }

    fn chain(&self, start: CFTypeRef) -> Vec<AxNode> {
        let mut out = Vec::new();
        let mut hold: Option<OwnedCf> = None;
        let mut cur: CFTypeRef = start;
        for _ in 0..14 {
            let role = self.string(cur, axs(A_ROLE)).unwrap_or_default();
            let identifier = self.string(cur, axs(A_IDENTIFIER)).unwrap_or_default();
            let subrole = self.string(cur, axs(A_SUBROLE)).unwrap_or_default();
            out.push(AxNode {
                role,
                identifier,
                subrole,
            });
            match self.element(cur, axs(A_PARENT)) {
                Some(p) => {
                    hold = Some(p);
                    cur = hold.as_ref().unwrap().as_ptr();
                }
                None => break,
            }
        }
        let _ = hold;
        out
    }

    fn set_string(&self, el: CFTypeRef, attr: CFStringRef, value: &str) -> bool {
        let Some(cf) = cf_string(value) else {
            return false;
        };
        let err = unsafe { AXUIElementSetAttributeValue(el, attr, cf.as_ptr()) };
        err == K_AX_ERROR_SUCCESS
    }

    fn value_of(&self, el: CFTypeRef) -> Option<String> {
        self.string(el, axs(A_VALUE))
            .or_else(|| self.string(el, axs(A_SELECTED_TEXT)))
    }
}

fn is_dialog_chain(chain: &[AxNode]) -> bool {
    chain.iter().any(|n| {
        n.identifier == "open-panel"
            || n.identifier == "save-panel"
            || n.subrole == "AXOpenPanel"
            || n.subrole == "AXSavePanel"
    })
}

fn is_goto_chain(chain: &[AxNode]) -> bool {
    chain.iter().any(|n| n.identifier == "GoToWindow")
}

fn is_text_field(role: &str) -> bool {
    role == "AXTextField" || role == "AXComboBox"
}

/// 诊断：检查某 pid 的聚焦元素与祖先链（`--probe ax`）。
pub fn describe_focused(pid: i32) -> FocusProbe {
    let mut p = FocusProbe {
        trusted: is_process_trusted(),
        ..Default::default()
    };
    let Some(ctx) = Ctx::new(pid) else {
        p.error = "create_app_failed".into();
        return p;
    };
    let Some(focused) = ctx.focused() else {
        p.error = "focused_element_unavailable".into();
        return p;
    };
    let chain = ctx.chain(focused.as_ptr());
    p.focused_role = chain.first().map(|n| n.role.clone()).unwrap_or_default();
    p.focused_identifier = chain
        .first()
        .map(|n| n.identifier.clone())
        .unwrap_or_default();
    p.dialog_found = is_dialog_chain(&chain);
    p.in_goto = is_goto_chain(&chain);
    p.chain = chain;
    p
}

// ---------------------------------------------------------------------------
// CGEvent 按键
// ---------------------------------------------------------------------------

unsafe fn post_key(keycode: u16, flags: u64, unicode: Option<&str>) {
    let src = CGEventSourceCreate(CG_EVENT_SOURCE_STATE_HID);
    for down in [true, false] {
        let ev = CGEventCreateKeyboardEvent(src, keycode, down);
        if ev.is_null() {
            continue;
        }
        CGEventSetFlags(ev, flags);
        if down {
            if let Some(s) = unicode {
                let u: Vec<u16> = s.encode_utf16().collect();
                CGEventKeyboardSetUnicodeString(ev, u.len(), u.as_ptr());
            }
        }
        let partial_pid = PARTIAL_TARGET_PID.load(Ordering::Relaxed);
        if partial_pid != 0 {
            CGEventPostToPid(partial_pid, ev);
        } else {
            CGEventPost(CG_HID_EVENT_TAP, ev);
        }
        CFRelease(ev as CFTypeRef);
    }
    if !src.is_null() {
        CFRelease(src as CFTypeRef);
    }
}

fn press_shift_cmd_g() {
    unsafe { post_key(KVK_ANSI_G, CG_FLAG_MASK_COMMAND | CG_FLAG_MASK_SHIFT, None) }
}

fn press_return() {
    unsafe { post_key(KVK_RETURN, 0, None) }
}

fn press_escape() {
    unsafe { post_key(KVK_ESCAPE, 0, None) }
}

fn press_cmd_a() {
    unsafe { post_key(KVK_ANSI_A, CG_FLAG_MASK_COMMAND, None) }
}

// ---------------------------------------------------------------------------
// 跳转
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct JumpOutcome {
    pub ok: bool,
    pub method: String,
    pub detail: String,
    pub dur_ms: u64,
}

fn normalize_for_compare(p: &str) -> String {
    let t = p.trim();
    let expanded = if let Some(rest) = t.strip_prefix("~/") {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{home}/{rest}")
    } else {
        t.to_string()
    };
    let expanded = if expanded.starts_with("file://") {
        objc2_foundation::NSURL::URLWithString(&objc2_foundation::NSString::from_str(&expanded))
            .and_then(|u| u.path().map(|p| p.to_string()))
            .unwrap_or(expanded)
    } else {
        expanded
    };
    crate::sources::normalize_path(&expanded)
}

fn holds(value: &str, path: &str) -> bool {
    if value.trim().is_empty() {
        return false;
    }
    normalize_for_compare(value) == normalize_for_compare(path)
}

fn still_focused(ctx: &Ctx, field: CFTypeRef) -> bool {
    match ctx.focused() {
        Some(f) => unsafe { CFEqual(f.as_ptr(), field) != 0 },
        None => false,
    }
}

fn read_back(ctx: &Ctx, field: CFTypeRef) -> Option<String> {
    ctx.value_of(field)
}

fn set_value(ctx: &Ctx, field: CFTypeRef, text: &str) -> bool {
    ctx.set_string(field, axs(A_VALUE), text)
}

fn insert_selected_text(ctx: &Ctx, field: CFTypeRef, text: &str) -> bool {
    // 先清空（AXValue），再用 AXSelectedText 插入（不经键盘，输入法免疫）
    let _ = set_value(ctx, field, "");
    ctx.set_string(field, axs(A_SELECTED_TEXT), text)
}

fn type_path(ctx: &Ctx, field: CFTypeRef, text: &str) -> bool {
    if text.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
        return false;
    }
    if !still_focused(ctx, field) {
        return false;
    }
    press_cmd_a();
    thread::sleep(Duration::from_millis(40));
    let units: Vec<u16> = text.encode_utf16().collect();
    for chunk in units.chunks(16) {
        let s = String::from_utf16_lossy(chunk);
        unsafe { post_key(0, 0, Some(&s)) };
        thread::sleep(Duration::from_millis(12));
    }
    true
}

fn find_goto_field(
    ctx: &Ctx,
    deadline: Instant,
    retry_at: Option<Instant>,
    mut pressed_retry: bool,
) -> Option<OwnedCf> {
    loop {
        if let Some(f) = ctx.focused() {
            let role = ctx.string(f.as_ptr(), axs(A_ROLE)).unwrap_or_default();
            let chain = ctx.chain(f.as_ptr());
            if is_text_field(&role) && is_goto_chain(&chain) {
                return Some(f);
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        if let Some(t) = retry_at {
            if !pressed_retry && now >= t {
                pressed_retry = true;
                press_shift_cmd_g();
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
}

struct PartialPidGuard;

impl Drop for PartialPidGuard {
    fn drop(&mut self) {
        PARTIAL_TARGET_PID.store(0, Ordering::Relaxed);
    }
}

/// 执行一次「跳转到 path」。
///
/// 前置：宿主 App 前台 + 对话框在最前（由调用方/内部校验）。返回成功/失败与 method。
pub fn jump(host_pid: i32, service_pid: i32, path: &str) -> JumpOutcome {
    let t0 = Instant::now();
    let mk = |ok: bool, method: &str, detail: &str| JumpOutcome {
        ok,
        method: method.to_string(),
        detail: detail.to_string(),
        dur_ms: t0.elapsed().as_millis() as u64,
    };

    let host_bundle = dialog::app_info_of(host_pid)
        .map(|a| a.bundle)
        .unwrap_or_default();
    let global_trusted = is_process_trusted_for(None);
    let target_trusted = if host_bundle.is_empty() {
        global_trusted
    } else {
        is_process_trusted_for(Some(&host_bundle))
    };
    if !target_trusted {
        return mk(false, "none", "ax_not_trusted");
    }
    // 27.3 部分授权：系统级投递会被静默丢弃，必须用 CGEventPostToPid 定向发送。
    PARTIAL_TARGET_PID.store(if global_trusted { 0 } else { host_pid }, Ordering::Relaxed);
    let _partial_guard = PartialPidGuard;
    if dialog::effective_frontmost_pid() != Some(host_pid) {
        return mk(false, "none", "app_not_frontmost");
    }
    if !dialog::host_still_on_top(host_pid, service_pid) {
        return mk(false, "none", "host_not_on_top");
    }
    let Some(ctx) = Ctx::new(host_pid) else {
        return mk(false, "none", "app_element_failed");
    };

    // L0 初始检查
    let Some(f0) = ctx.focused() else {
        return mk(false, "none", "no_focused_element");
    };
    let chain0 = ctx.chain(f0.as_ptr());
    if !is_dialog_chain(&chain0) {
        return mk(false, "none", "dialog_not_in_ax");
    }

    let field: OwnedCf;
    if is_text_field(&ctx.string(f0.as_ptr(), axs(A_ROLE)).unwrap_or_default())
        && is_goto_chain(&chain0)
    {
        field = f0;
    } else {
        press_shift_cmd_g();
        let deadline = Instant::now() + Duration::from_millis(2000);
        let retry_at = Some(Instant::now() + Duration::from_millis(800));
        match find_goto_field(&ctx, deadline, retry_at, false) {
            Some(f) => field = f,
            None => {
                press_escape();
                return mk(false, "none", "goto_field_not_found");
            }
        }
    }
    let fptr = field.as_ptr();

    // 填值（三级）
    let text = if path == "/" {
        "/".to_string()
    } else {
        format!("{}/", path.trim_end_matches('/'))
    };
    let mut method = "ax_value";
    let mut ok = false;
    if set_value(&ctx, fptr, &text) {
        thread::sleep(Duration::from_millis(100));
        if read_back(&ctx, fptr)
            .map(|v| holds(&v, path))
            .unwrap_or(false)
        {
            ok = true;
        }
    }
    if !ok && still_focused(&ctx, fptr) && insert_selected_text(&ctx, fptr, &text) {
        thread::sleep(Duration::from_millis(100));
        if read_back(&ctx, fptr)
            .map(|v| holds(&v, path))
            .unwrap_or(false)
        {
            ok = true;
            method = "ax_insert";
        }
    }
    if !ok && still_focused(&ctx, fptr) && type_path(&ctx, fptr, &text) {
        thread::sleep(Duration::from_millis(150));
        if read_back(&ctx, fptr)
            .map(|v| holds(&v, path))
            .unwrap_or(false)
        {
            ok = true;
            method = "typed";
        }
    }
    if !ok {
        press_escape();
        return mk(false, "none", "value_not_accepted");
    }

    // 填值后再次确认焦点仍在字段（否则 Return 可能落到「存储」按钮）
    if !still_focused(&ctx, fptr) {
        return mk(false, method, "lost_focus_after_fill");
    }

    // L2 Return
    press_return();
    let mut left = false;
    for i in 0..12 {
        thread::sleep(Duration::from_millis(100));
        if i == 4 && still_focused(&ctx, fptr) {
            press_return();
        }
        if !still_focused(&ctx, fptr) {
            left = true;
            break;
        }
    }
    if left {
        mk(true, method, "ok")
    } else {
        // 慢磁盘/慢挂载：系统仍在处理，视为成功
        mk(true, method, "ok_slow")
    }
}

/// 复制兜底用：把路径写入剪贴板（主线程调用）。
pub fn copy_to_clipboard(path: &str) {
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::NSString;
    let pb = NSPasteboard::generalPasteboard();
    unsafe {
        pb.clearContents();
        pb.setString_forType(
            &NSString::from_str(path),
            objc2_app_kit::NSPasteboardTypeString,
        );
    }
}

/// 无对话框时在 Finder 打开（主线程调用）。
pub fn open_in_finder(path: &str) {
    use objc2_foundation::{NSString, NSURL};
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
    let _ = ws.openURL(&url);
}

/// 通过 NSRunningApplication 确认某 pid 是否还在运行（诊断用）。
#[allow(dead_code)]
pub fn pid_alive(pid: i32) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some()
}

pub fn dummy_void(_: *const c_void) {}
