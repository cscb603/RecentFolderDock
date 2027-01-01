//! 托盘图标 + 右键菜单（Microsoft 官方标准，Win10/Win11 通用）。
//!
//! 依据：
//! - Microsoft Learn `TrackPopupMenu` 备注：托盘菜单必须
//!   `SetForegroundWindow` → `TrackPopupMenu` → `PostMessage(hwnd, WM_NULL, 0, 0)`
//!   三步齐全。缺 `WM_NULL` 时，**第二次及以后**弹菜单会「出现后立即消失」；
//!   缺 `SetForegroundWindow` 时，点菜单外部无法关闭。
//! - Win7 SDK 官方案例 `NotificationIcon.cpp`：用固定 `NIF_GUID` + `guidItem`
//!   标识图标（强杀/崩溃后不会叠加幽灵图标），`NIM_ADD` 后 `NIM_SETVERSION`
//!   升到 `NOTIFYICON_VERSION_4`；V4 右键事件 `WM_CONTEXTMENU`（坐标在 `wParam`），
//!   左键/键盘选中 `NIN_SELECT`，菜单用 `TPM_RETURNCMD` 取选中项。
//! - 旧式（`uVersion=0`）的 `WM_RBUTTONUP/WM_RBUTTONDOWN/WM_LBUTTONUP`
//!   始终作为兼容分支保留，老系统或特殊 Shell 同样可用。

use std::sync::atomic::{AtomicI32, AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    NIF_GUID, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIM_SETVERSION, NIN_SELECT, NOTIFY_ICON_DATA_FLAGS, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
    NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallNextHookEx, CreatePopupMenu, DestroyMenu, GetCursorPos, GetIconInfo, HHOOK,
    HICON, HMENU, MENU_ITEM_FLAGS, MF_CHECKED, MF_STRING, MF_UNCHECKED, MSLLHOOKSTRUCT,
    PostMessageW, SetForegroundWindow, SetWindowsHookExW, TPM_LEFTALIGN, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TRACK_POPUP_MENU_FLAGS, TrackPopupMenu, UnhookWindowsHookEx, WH_MOUSE_LL,
    WM_CONTEXTMENU, WM_NULL, WM_RBUTTONDOWN, WM_RBUTTONUP,
};
use windows::core::{GUID, HSTRING, PCWSTR};

/// 托盘回调消息（uCallbackMessage）。
pub const WM_APP_TRAY: u32 = 0x8000 + 4;
/// 通知区右键兜底消息（由 WH_MOUSE_LL 在命中本图标矩形后投递）。
pub const WM_APP_TRAY_HOOK: u32 = 0x8000 + 6;
/// 右键菜单项 ID（由 `show_menu` 返回给主循环统一处理）。
pub const MENU_SHOW: usize = 4;
pub const MENU_AUTOSTART: usize = 1;
pub const MENU_EXIT: usize = 2;
pub const MENU_AUTO_POPUP: usize = 3;

/// 本程序专属固定 GUID：所有 Shell_NotifyIcon 调用必须带同一 GUID，
/// 这样重启/强杀后不会在通知区叠加指向死窗口的幽灵图标。
const TRAY_GUID: GUID = GUID::from_values(
    0xa3e7c1b4,
    0x5d82,
    0x4f19,
    [0x9c, 0x6e, 0x2b, 0x84, 0xd7, 0xf0, 0xa3, 0x15],
);

/// 注册/修改图标的标志组合（GUID + 图标 + 回调消息 + 提示文本）。
const TRAY_FLAGS: NOTIFY_ICON_DATA_FLAGS =
    NOTIFY_ICON_DATA_FLAGS(NIF_ICON.0 | NIF_MESSAGE.0 | NIF_TIP.0 | NIF_GUID.0);

/// 解析托盘回调事件，返回 (事件码, V4 屏幕坐标)。
/// - V4（`NOTIFYICON_VERSION_4`）：`LOWORD(lParam)` = 事件，`wParam` 打包有符号 16 位 x/y。
/// - 旧式（`uVersion=0`）：`LOWORD(lParam)` = 鼠标消息，坐标由 `show_menu` 用 `GetCursorPos` 取。
pub fn parse_callback(wparam: WPARAM, lparam: LPARAM) -> (u32, Option<POINT>) {
    let event = (lparam.0 as u32) & 0xFFFF;
    let x = (wparam.0 as u32 & 0xFFFF) as i16 as i32;
    let y = ((wparam.0 as u32 >> 16) & 0xFFFF) as i16 as i32;
    if (event == WM_CONTEXTMENU || event == NIN_SELECT) && x > 0 && y > 0 {
        (event, Some(POINT { x, y }))
    } else {
        (event, None)
    }
}

pub struct Tray {
    hwnd: HWND,
}

impl Tray {
    /// 注册托盘图标，返回 None 表示失败（不影响核心功能）。
    pub fn create(hwnd: HWND, icon: HICON) -> Option<Self> {
        // 严格按官方顺序：先 NIM_ADD（不设 uVersion），再 NIM_SETVERSION 升到 V4。
        let nid = Self::make_nid(hwnd, icon);
        let mut icon_info = Default::default();
        let icon_ok = unsafe { GetIconInfo(icon, &mut icon_info) }.is_ok();
        if icon_ok {
            let _ =
                unsafe { windows::Win32::Graphics::Gdi::DeleteObject(icon_info.hbmColor.into()) };
            let _ =
                unsafe { windows::Win32::Graphics::Gdi::DeleteObject(icon_info.hbmMask.into()) };
        }
        crate::log(&format!(
            "托盘注册 cbSize={} uCallbackMessage={:#x} hIcon={:?} icon_valid={}",
            nid.cbSize, nid.uCallbackMessage, icon.0, icon_ok
        ));
        let add_ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
        if !add_ok {
            // GUID 已存在（Explorer 残留）时先删再添，避免静默失败。
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &Self::guid_only(hwnd)) };
            let retry = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
            crate::log(&format!(
                "托盘 NIM_ADD 首次失败，NIM_DELETE 后重试 -> {retry}"
            ));
            if !retry {
                crate::log("托盘图标 NIM_ADD 失败");
                return None;
            }
        }

        let mut ver = Self::guid_only(hwnd);
        ver.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        // 失败则退回旧式鼠标回调（main.rs 已兼容），不影响可用性。
        let ver_ok = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &ver) }.as_bool();
        crate::log(&format!(
            "托盘 NIM_ADD={} NIM_SETVERSION={} (V4)",
            add_ok, ver_ok
        ));
        if !ver_ok {
            crate::log("托盘 NIM_SETVERSION 失败，退回旧式鼠标回调");
        }
        refresh_rect_cache();
        Some(Self { hwnd })
    }

    fn guid_only(hwnd: HWND) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uFlags: NOTIFY_ICON_DATA_FLAGS(NIF_GUID.0),
            guidItem: TRAY_GUID,
            ..Default::default()
        }
    }

    fn make_nid(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uFlags: TRAY_FLAGS,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: icon,
            guidItem: TRAY_GUID,
            ..Default::default()
        };
        // 提示文本：最多 127 个 UTF-16 字符 + null。
        let tip: Vec<u16> = "最近文件夹快跳".encode_utf16().collect();
        let n = tip.len().min(nid.szTip.len() - 1);
        nid.szTip[..n].copy_from_slice(&tip[..n]);
        nid
    }

    /// 检查本程序图标是否仍在通知区（Explorer 重启 / 通知区重建后会消失）。
    pub fn is_present(&self) -> bool {
        let ident = NOTIFYICONIDENTIFIER {
            cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.hwnd,
            uID: 0,
            guidItem: TRAY_GUID,
        };
        unsafe { Shell_NotifyIconGetRect(&ident) }.is_ok()
    }

    /// 移除托盘图标（退出前调用）。
    pub fn remove(&self) {
        let nid = Self::guid_only(self.hwnd);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }

    /// 托盘气泡通知（热键注册失败等用户须知的异常）。
    pub fn notify(&self, title: &str, text: &str) {
        let mut nid = Self::guid_only(self.hwnd);
        nid.uFlags = NOTIFY_ICON_DATA_FLAGS(NIF_INFO.0 | NIF_GUID.0);
        let info: Vec<u16> = text.encode_utf16().collect();
        let n_info = info.len().min(nid.szInfo.len() - 1);
        nid.szInfo[..n_info].copy_from_slice(&info[..n_info]);
        let title_w: Vec<u16> = title.encode_utf16().collect();
        let n_title = title_w.len().min(nid.szInfoTitle.len() - 1);
        nid.szInfoTitle[..n_title].copy_from_slice(&title_w[..n_title]);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// 在光标处弹出右键菜单，返回用户选中的菜单项 ID（None = 取消）。
    ///
    /// 严格遵循 Microsoft `TrackPopupMenu` 备注的三步顺序，缺一不可：
    /// 1. `SetForegroundWindow` — 保证点击菜单外部能关闭；
    /// 2. `TrackPopupMenu(TPM_RETURNCMD)` — 模态菜单，直接返回选中 ID，
    ///    不再经 `WM_COMMAND` 重入消息循环；
    /// 3. `PostMessage(hwnd, WM_NULL, 0, 0)` — 强制切换任务到本线程，
    ///    根治「第二次及以后右键菜单闪一下就没了」。
    pub fn show_menu(
        &self,
        pt: Option<POINT>,
        autostart_enabled: bool,
        auto_popup_enabled: bool,
    ) -> Option<usize> {
        let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
            return None;
        };
        self.append(menu, "呼出浮窗 (Ctrl+Shift+F)", MENU_SHOW, MF_STRING);
        self.append(
            menu,
            "自动弹出",
            MENU_AUTO_POPUP,
            if auto_popup_enabled {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            },
        );
        self.append(
            menu,
            "开机自启",
            MENU_AUTOSTART,
            if autostart_enabled {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            },
        );
        self.append(menu, "退出 (Ctrl+Shift+Q)", MENU_EXIT, MF_STRING);

        let mut pos = pt.unwrap_or_default();
        if pos.x <= 0 || pos.y <= 0 {
            pos = POINT::default();
            let _ = unsafe { GetCursorPos(&mut pos) };
        }

        let cmd = unsafe {
            let _ = SetForegroundWindow(self.hwnd);
            let ret = TrackPopupMenu(
                menu,
                TRACK_POPUP_MENU_FLAGS(TPM_LEFTALIGN.0 | TPM_RIGHTBUTTON.0 | TPM_RETURNCMD.0),
                pos.x,
                pos.y,
                None,
                self.hwnd,
                None,
            );
            // 官方必需：放在 TrackPopupMenu 之后，不可提前。
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            ret
        };
        unsafe {
            let _ = DestroyMenu(menu);
        }
        let id = cmd.0 as usize;
        (id != 0).then_some(id)
    }

    fn append(&self, menu: HMENU, text: &str, id: usize, extra: MENU_ITEM_FLAGS) {
        let h = HSTRING::from(text);
        unsafe {
            let _ = AppendMenuW(
                menu,
                MENU_ITEM_FLAGS(MF_STRING.0 | extra.0),
                id,
                PCWSTR(h.as_ptr()),
            );
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.remove();
        clear_rect_cache();
    }
}

// ── 通知区右键兜底 ──────────────────────────────────────────────────────────
// 背景：某些 Win10 通知区实现会在右键本图标时吞掉 uCallbackMessage，或把右键
// 错报成 NIN_SELECT（表现为「右键却弹出备选框」）。此处使用两个均为 Windows
// 官方 API 的机制组合，不子类化 Explorer、不注入 DLL：
//   1. Shell_NotifyIconGetRect：按固定 GUID 取本图标在通知区的精确屏幕矩形；
//   2. WH_MOUSE_LL：低频缓存矩形比对，命中时拦截右键并投递 WM_APP_TRAY_HOOK，
//      由主消息循环弹自己的菜单（绝不在钩子回调里做 GDI/模态操作）。
// 钩子回调只做 4 次整数比较，微秒级返回，不影响全局鼠标流畅度。

static HOOK_TARGET: AtomicIsize = AtomicIsize::new(0);
static ICON_RECT: [AtomicI32; 4] = [
    AtomicI32::new(0),
    AtomicI32::new(0),
    AtomicI32::new(0),
    AtomicI32::new(0),
];

/// 刷新本图标通知区矩形缓存（启动时、重建后、定时调用）。
pub fn refresh_rect_cache() {
    let ident = NOTIFYICONIDENTIFIER {
        cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: HWND(HOOK_TARGET.load(Ordering::Relaxed) as *mut _),
        uID: 0,
        guidItem: TRAY_GUID,
    };
    if let Ok(rect) = unsafe { Shell_NotifyIconGetRect(&ident) } {
        let changed = ICON_RECT[0].load(Ordering::Relaxed) != rect.left
            || ICON_RECT[1].load(Ordering::Relaxed) != rect.top
            || ICON_RECT[2].load(Ordering::Relaxed) != rect.right
            || ICON_RECT[3].load(Ordering::Relaxed) != rect.bottom;
        ICON_RECT[0].store(rect.left, Ordering::Relaxed);
        ICON_RECT[1].store(rect.top, Ordering::Relaxed);
        ICON_RECT[2].store(rect.right, Ordering::Relaxed);
        ICON_RECT[3].store(rect.bottom, Ordering::Relaxed);
        if changed {
            crate::log(&format!(
                "托盘图标通知区矩形 ({},{})-({},{})",
                rect.left, rect.top, rect.right, rect.bottom
            ));
        }
    } else {
        clear_rect_cache();
    }
}

fn clear_rect_cache() {
    for cell in &ICON_RECT {
        cell.store(0, Ordering::Relaxed);
    }
}

fn point_in_cached_rect(x: i32, y: i32) -> bool {
    let l = ICON_RECT[0].load(Ordering::Relaxed);
    let t = ICON_RECT[1].load(Ordering::Relaxed);
    let r = ICON_RECT[2].load(Ordering::Relaxed);
    let b = ICON_RECT[3].load(Ordering::Relaxed);
    // 边距放宽 2px，覆盖 DPI 取整误差；矩形无效（全 0）时不命中。
    r > l && b > t && x >= l - 2 && x <= r + 2 && y >= t - 2 && y <= b + 2
}

/// 从兜底消息解出屏幕坐标。
pub fn parse_hook_point(wparam: WPARAM, lparam: LPARAM) -> POINT {
    let lo = wparam.0 as u32;
    let hi = lparam.0 as u32;
    POINT {
        x: lo as i32,
        y: hi as i32,
    }
}

pub struct TrayHook {
    hhook: HHOOK,
}

impl TrayHook {
    /// 在主线程安装 WH_MOUSE_LL；失败返回 None，官方回调仍照常工作。
    pub fn install(hwnd: HWND) -> Option<Self> {
        HOOK_TARGET.store(hwnd.0 as isize, Ordering::Relaxed);
        refresh_rect_cache();
        let hook =
            unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), None, 0) }.ok()?;
        crate::log("托盘右键兜底钩子 WH_MOUSE_LL 已安装");
        Some(Self { hhook: hook })
    }
}

impl Drop for TrayHook {
    fn drop(&mut self) {
        let _ = unsafe { UnhookWindowsHookEx(self.hhook) };
        HOOK_TARGET.store(0, Ordering::Relaxed);
        clear_rect_cache();
    }
}

unsafe extern "system" fn low_level_mouse_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    if code >= 0
        && (wparam.0 as u32 == WM_RBUTTONUP || wparam.0 as u32 == WM_RBUTTONDOWN)
        && let Some(info) = unsafe { (lparam.0 as *const MSLLHOOKSTRUCT).as_ref() }
        && point_in_cached_rect(info.pt.x, info.pt.y)
    {
        let hwnd = HWND(HOOK_TARGET.load(Ordering::Relaxed) as *mut _);
        if !hwnd.0.is_null() {
            if wparam.0 as u32 == WM_RBUTTONUP {
                // 只投递消息，不在钩子里弹菜单（避免阻塞系统钩子链）。
                let _ = unsafe {
                    PostMessageW(
                        Some(hwnd),
                        WM_APP_TRAY_HOOK,
                        WPARAM(info.pt.x as usize),
                        LPARAM(info.pt.y as isize),
                    )
                };
            }
            // 拦截本图标上的右键：防止 Explorer 弹出通知区自带菜单/错报成左键。
            return windows::Win32::Foundation::LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
