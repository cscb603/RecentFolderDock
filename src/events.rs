//! 事件层：SetWinEventHook 监听文件对话框（#32770）出现/销毁，自动通知主线程。
//!
//! 设计（白皮书 v2.0 §六/§七）：
//! - `WINEVENT_OUTOFCONTEXT` 不注入 DLL、跨进程有序投递。
//! - 回调里只做极轻量判断（类名 + 子控件探测）+ `PostMessageW`，杜绝重入与拖慢系统派发。
//! - 文件对话框判定：#32770 且含 `SHELLDLL_DefView`（经典）或 `DirectUIHWND`（现代）子控件。

use std::sync::OnceLock;
use std::sync::atomic::{AtomicI64, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW,
    EVENT_SYSTEM_DIALOGEND, EVENT_SYSTEM_DIALOGSTART, EnumChildWindows, GetClassNameW, IsWindow,
    PostMessageW, WINEVENT_OUTOFCONTEXT,
};
use windows::core::BOOL;

/// 主线程消息窗口句柄（由 main 注册）。
static MSG_WINDOW: OnceLock<isize> = OnceLock::new();

/// 当前正在显示的对话框 hwnd（用于在销毁时精确匹配，避免误报；
/// 同时作为去重键：同一对话框已在显示中则不再重复通知 SHOWN）。
static CURRENT_DIALOG: AtomicI64 = AtomicI64::new(0);

/// 自定义消息：文件对话框出现 / 销毁。
pub const WM_APP_DIALOG_SHOWN: u32 = 0x8000 + 1; // WM_APP + 1
pub const WM_APP_DIALOG_HIDDEN: u32 = 0x8000 + 2; // WM_APP + 2

/// 事件监视器：持有 hook 句柄，Drop 时卸载。
pub struct EventWatcher {
    hooks: Vec<HWINEVENTHOOK>,
}

impl EventWatcher {
    /// 安装 WinEvent hook。`msg_window` 是主线程消息窗口（接收 PostMessage）。
    pub fn start(msg_window: HWND) -> Option<Self> {
        MSG_WINDOW.set(msg_window.0 as isize).ok()?;

        let mut hooks = Vec::new();
        // 1) 对话框开始/结束（comdlg32 触发；DIALOGEND 作为 DESTROY 漏收时的兜底）
        let h1 = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_DIALOGSTART,
                EVENT_SYSTEM_DIALOGEND,
                None,
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        // 2) 对象创建/显示/销毁（覆盖现代与自绘对话框）
        let h2 = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_CREATE,
                EVENT_OBJECT_SHOW,
                None,
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };

        if h1.is_invalid() || h2.is_invalid() {
            // 任一失败则全部回滚。
            unsafe {
                if !h1.is_invalid() {
                    let _ = UnhookWinEvent(h1);
                }
                if !h2.is_invalid() {
                    let _ = UnhookWinEvent(h2);
                }
            }
            return None;
        }
        // 3) 对话框被隐藏（而非销毁）时兜底收起浮窗，避免浮窗滞留屏幕。
        let h3 = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_HIDE,
                EVENT_OBJECT_HIDE,
                None,
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if h3.is_invalid() {
            unsafe {
                let _ = UnhookWinEvent(h1);
                let _ = UnhookWinEvent(h2);
            }
            return None;
        }
        hooks.push(h1);
        hooks.push(h2);
        hooks.push(h3);
        Some(Self { hooks })
    }

    /// 是否已成功安装钩子（供诊断/自检使用）。
    #[allow(dead_code)]
    pub fn running(&self) -> bool {
        !self.hooks.is_empty()
    }
}

impl Drop for EventWatcher {
    fn drop(&mut self) {
        for h in &self.hooks {
            unsafe {
                let _ = UnhookWinEvent(*h);
            }
        }
    }
}

/// WinEvent 回调（在安装线程的消息循环中派发，只入队不干活）。
unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // OBJID_WINDOW == 0：只关心顶层窗口对象。
    if id_object != 0 || hwnd.0.is_null() {
        return;
    }

    match event {
        EVENT_SYSTEM_DIALOGSTART | EVENT_OBJECT_CREATE | EVENT_OBJECT_SHOW => {
            let Some(list_view) = find_list_view(hwnd) else {
                return;
            };
            // 去重：该对话框已在显示中（异步加载会连发 DIALOGSTART/CREATE/SHOW），
            // 不再重复通知，避免浮窗反复 show 并把自动收起计时反复重置。
            // 兜底：若旧 hwnd 已失效（DESTROY 漏收 / 进程崩溃），立即放行新对话框。
            let key = hwnd.0 as i64;
            let cur = CURRENT_DIALOG.load(Ordering::SeqCst);
            if cur != 0 && unsafe { IsWindow(Some(HWND(cur as *mut _))) }.0 != 0 && key == cur {
                return;
            }
            CURRENT_DIALOG.store(key, Ordering::SeqCst);
            post(WM_APP_DIALOG_SHOWN, hwnd, list_view);
        }
        EVENT_OBJECT_DESTROY | EVENT_OBJECT_HIDE | EVENT_SYSTEM_DIALOGEND => {
            // 只有「当前对话框本身」销毁/隐藏/结束才通知隐藏，忽略子控件/其他窗口。
            if hwnd.0 as i64 != CURRENT_DIALOG.load(Ordering::SeqCst) {
                return;
            }
            CURRENT_DIALOG.store(0, Ordering::SeqCst);
            post(WM_APP_DIALOG_HIDDEN, hwnd, HWND(std::ptr::null_mut()));
        }
        _ => {}
    }
}

fn post(msg: u32, dlg: HWND, list_view: HWND) {
    if let Some(&mw) = MSG_WINDOW.get() {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(mw as *mut _)),
                msg,
                WPARAM(dlg.0 as usize),
                LPARAM(list_view.0 as isize),
            );
        }
    }
}

/// 识别文件对话框并定位其文件列表控件（#32770 + SHELLDLL_DefView/DirectUIHWND）。
/// 返回文件列表控件的 hwnd，浮窗将紧贴它显示。
fn find_list_view(hwnd: HWND) -> Option<HWND> {
    let mut buf = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        return None;
    }
    if String::from_utf16_lossy(&buf[..n as usize]) != "#32770" {
        return None;
    }

    // 探测子控件：经典对话框有 SHELLDLL_DefView，现代对话框有 DirectUIHWND。
    let mut list_hwnd: isize = 0;
    unsafe {
        let _ = EnumChildWindows(
            Some(hwnd),
            Some(enum_child_proc),
            LPARAM(std::ptr::from_mut(&mut list_hwnd) as isize),
        );
    }
    if list_hwnd == 0 {
        None
    } else {
        Some(HWND(list_hwnd as *mut _))
    }
}

unsafe extern "system" fn enum_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = unsafe { &mut *(lparam.0 as *mut isize) };
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n > 0 {
        let name = String::from_utf16_lossy(&buf[..n as usize]);
        if name == "SHELLDLL_DefView" || name == "DirectUIHWND" {
            *out = hwnd.0 as isize;
            return BOOL(0); // 停止枚举
        }
    }
    BOOL(1) // 继续
}
