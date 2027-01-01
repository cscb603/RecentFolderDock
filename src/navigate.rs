//! 跳转层：把目标文件夹写入文件对话框的地址栏并导航。
//!
//! 本机实测 + QuickSwitch 开源方案验证后的三级降级：
//! 1. 地址栏主通道：地址栏是 `ComboBoxEx32`（父链含 `Address Band Root`），
//!    内含一个 `Edit`，直接 `WM_SETTEXT` 写路径 + 回车即可导航（无需 UIA/Ctrl+L）。
//! 2. 剪贴板兜底：复制路径，用户手动 Ctrl+V 到地址栏。

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClassNameW, GetParent, SW_SHOWNORMAL, SendMessageW, WM_GETTEXT,
    WM_GETTEXTLENGTH, WM_KEYDOWN, WM_KEYUP, WM_SETTEXT,
};
use windows::core::{BOOL, HSTRING, PCWSTR};

/// 回车键虚拟键码。
const VK_RETURN: usize = 0x0D;

/// 跳转结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavResult {
    /// 地址栏写入成功并已回车导航。
    Ok,
    /// 已降级：路径复制到剪贴板。
    Clipboard,
    /// 完全失败。
    Failed,
}

/// 执行跳转：`dlg_hwnd` 为目标文件对话框句柄。
pub fn navigate_to(dlg_hwnd: isize, path: &str) -> NavResult {
    let target = path.trim_end_matches(['\\', '/']).to_string();
    let dlg = HWND(dlg_hwnd as *mut _);

    // 1) 地址栏主通道。
    if let Some(edit) = find_address_edit(dlg) {
        let h = HSTRING::from(&target);
        unsafe {
            let _ = SendMessageW(
                edit,
                WM_SETTEXT,
                Some(WPARAM(0)),
                Some(LPARAM(h.as_ptr() as isize)),
            );
        }
        // 回读校验：地址栏是否被 shell 接受。
        if get_text(edit).trim_end_matches(['\\', '/']) == target {
            unsafe {
                let _ = SendMessageW(edit, WM_KEYDOWN, Some(WPARAM(VK_RETURN)), Some(LPARAM(0)));
                let _ = SendMessageW(edit, WM_KEYUP, Some(WPARAM(VK_RETURN)), Some(LPARAM(0)));
            }
            return NavResult::Ok;
        }
    }

    // 2) 剪贴板兜底（原生 Win32，零重依赖）。
    if set_clipboard_text(&target) {
        return NavResult::Clipboard;
    }
    NavResult::Failed
}

/// 原生剪贴板写入 CF_UNICODETEXT。
/// SetClipboardData 成功后系统接管 hmem，不可再释放。
fn set_clipboard_text(text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        if EmptyClipboard().is_err() {
            let _ = CloseClipboard();
            return false;
        }
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hmem);
        let ok = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hmem.0))).is_ok();
        let _ = CloseClipboard();
        ok
    }
}

/// 在资源管理器打开文件夹（快捷键呼出、无对话框时用）。
/// 返回是否成功（ShellExecuteW 返回值 > 32 视为成功）。
pub fn open_in_explorer(path: &str) -> bool {
    let target = HSTRING::from(path);
    let op = HSTRING::from("open");
    let ret = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    ret.0 as usize > 32
}

/// 定位地址栏 Edit：枚举对话框所有 `Edit` 控件，找父链含 `Address Band Root` 的那个。
fn find_address_edit(dlg: HWND) -> Option<HWND> {
    let mut edit: isize = 0;
    unsafe {
        let _ = EnumChildWindows(
            Some(dlg),
            Some(find_addr_proc),
            LPARAM(std::ptr::from_mut(&mut edit) as isize),
        );
    }
    if edit == 0 {
        None
    } else {
        Some(HWND(edit as *mut _))
    }
}

unsafe extern "system" fn find_addr_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let mut buf = [0u16; 16];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 || String::from_utf16_lossy(&buf[..n as usize]) != "Edit" {
        return BOOL(1);
    }
    // 向上爬父链，找 "Address Band Root"（地址栏容器）。
    let mut current = hwnd;
    for _ in 0..8 {
        let Ok(parent) = (unsafe { GetParent(current) }) else {
            break;
        };
        let mut pb = [0u16; 64];
        let pn = unsafe { GetClassNameW(parent, &mut pb) };
        if pn > 0 && String::from_utf16_lossy(&pb[..pn as usize]) == "Address Band Root" {
            let out = unsafe { &mut *(lparam.0 as *mut isize) };
            *out = hwnd.0 as isize;
            return BOOL(0); // 停止枚举
        }
        current = parent;
    }
    BOOL(1)
}

/// 读取控件文本（用于回读校验）。
/// 注意：跨进程读 Edit 内容必须用 `WM_GETTEXT`（系统 marshal），
/// `GetWindowTextW` 对跨进程控件会失败返回空。
/// 长度先用 `WM_GETTEXTLENGTH` 探明、按需分配 —— 固定小缓冲会把
/// 超长路径截断，回读比对不等而误判跳转失败。
fn get_text(hwnd: HWND) -> String {
    let len = unsafe { SendMessageW(hwnd, WM_GETTEXTLENGTH, None, None) }.0;
    let cap = (len.max(0) as usize + 1).max(64);
    let mut buf = vec![0u16; cap];
    let n = unsafe {
        SendMessageW(
            hwnd,
            WM_GETTEXT,
            Some(WPARAM(buf.len())),
            Some(LPARAM(buf.as_mut_ptr() as isize)),
        )
    }
    .0;
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}
