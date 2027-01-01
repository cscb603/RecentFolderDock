// 隐藏控制台窗口：纯 GUI 工具，双击不弹黑框。
#![windows_subsystem = "windows"]

mod autostart;
mod config;
mod data_source;
mod events;
mod global_recent;
mod navigate;
mod pane;
mod tray;

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT,
    WPARAM,
};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowW, GetForegroundWindow,
    GetMessageW, GetWindowThreadProcessId, HCURSOR, HICON, LoadIconW, MB_OK, MSG, MessageBoxW,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetTimer,
    TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_DESTROY, WM_HOTKEY, WM_LBUTTONUP,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER, WNDCLASS_STYLES, WNDCLASSW,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};

/// 全局快捷键 id（Ctrl+Shift+F 呼出浮窗）。
const HOTKEY_ID: i32 = 1;
/// 全局快捷键 id（Ctrl+Shift+Q 直接退出，不依赖托盘回调）。
const HOTKEY_EXIT_ID: i32 = 2;
/// 托盘图标存在性自检定时器 id（10 秒一次，开销可忽略）。
const TIMER_TRAY_CHECK: usize = 9;
/// 通知区图标矩形缓存刷新定时器 id（2 秒一次，覆盖 chevron 展开/任务栏移动）。
const TIMER_TRAY_RECT: usize = 10;

/// 最近一次收到官方托盘回调的毫秒时间戳（用于右键兜底去重）。
static LAST_TRAY_CB_MS: AtomicU64 = AtomicU64::new(0);

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
/// 系统设置变化（深浅色切换实时刷新）。
const WM_SETTINGCHANGE: u32 = 0x001A;

fn main() {
    // Per-Monitor V2 DPI 感知：浮窗在高分屏上清晰渲染（须在任何窗口创建前设置）。
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // 0) CLI 子命令（AI 管理接口）：在单实例互斥之前分流，结果写 cli_result.txt。
    let args: Vec<String> = std::env::args().collect();
    if let Some(cmd) = args.get(1).map(String::as_str)
        && let Some(ok) = run_cli(cmd, args.get(2).map(String::as_str))
    {
        std::process::exit(if ok { 0 } else { 1 });
    }

    // 1) 单实例互斥：已有实例在运行则直接退出，避免重复挂钩（白皮书 §十三）。
    let Some(_single_instance) = acquire_single_instance() else {
        return;
    };

    let Some(hinstance): Option<HINSTANCE> =
        (unsafe { GetModuleHandleW(None) }).ok().map(Into::into)
    else {
        return;
    };
    let Some(msg_hwnd) = create_msg_window(hinstance) else {
        return;
    };

    // 2) 浮窗（展示层）。
    let Some(pane) = pane::Pane::create(msg_hwnd, hinstance) else {
        return;
    };

    // 3) 托盘图标（右键：开机自启开关 + 退出）。
    let icon = load_app_icon(hinstance);
    let mut tray_icon = tray::Tray::create(msg_hwnd, icon);
    if tray_icon.is_none() {
        log("托盘图标注册失败（不影响核心功能）");
    }
    // Win10 通知区右键回调兜底：官方 Shell_NotifyIconGetRect + WH_MOUSE_LL。
    let _tray_hook = tray::TrayHook::install(msg_hwnd);
    unsafe {
        let _ = SetTimer(Some(msg_hwnd), TIMER_TRAY_RECT, 2_000, None);
    }

    // Explorer 重启 / 通知区重建后会广播 TaskbarCreated，按官方标准必须重新注册图标。
    let taskbar_created_name = HSTRING::from("TaskbarCreated");
    let taskbar_created = unsafe { RegisterWindowMessageW(PCWSTR(taskbar_created_name.as_ptr())) };
    // 同时加低频自检兜底：某些 Win10 通知区重建不发 TaskbarCreated，也能自愈。
    unsafe {
        let _ = SetTimer(Some(msg_hwnd), TIMER_TRAY_CHECK, 10_000, None);
    }

    // 4) 全局快捷键：Ctrl+Shift+F 呼出浮窗（FR3，白皮书 §二）。
    if unsafe {
        RegisterHotKey(
            Some(msg_hwnd),
            HOTKEY_ID,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0),
            0x46, // 'F'
        )
    }
    .is_err()
    {
        log("全局快捷键注册失败（可能被其他程序占用）");
        if let Some(t) = &tray_icon {
            t.notify(
                "快捷键注册失败",
                "Ctrl+Shift+F 被其他程序占用；可用托盘右键菜单「呼出浮窗」",
            );
        }
    }
    // 可靠退出通道：不依赖托盘右键/通知区事件派发，Ctrl+Shift+Q 直接退出。
    if unsafe {
        RegisterHotKey(
            Some(msg_hwnd),
            HOTKEY_EXIT_ID,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0),
            0x51, // 'Q'
        )
    }
    .is_err()
    {
        log("退出热键 Ctrl+Shift+Q 注册失败（仍可用浮窗顶栏「×」退出）");
    }

    // 5) 事件监视（自动检测文件对话框）。
    let _watcher = events::EventWatcher::start(msg_hwnd);

    // 6) MRU 事件驱动后台刷新：注册表一变立即更新，空闲 0 CPU，弹窗只读内存缓存。
    std::thread::spawn(data_source::run_mru_watcher);

    // 会话状态：频次热加载 + 当前列表 + 当前对话框句柄（0 = 快捷键呼出）。
    // 配置不驻留：每个分支入口现读 config.ini，磁盘永远是真值。
    let mut usage = config::UsageStore::load();
    let mut folders: Vec<data_source::RecentFolder> = Vec::new();
    let mut current_dlg: isize = 0;

    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        match msg.message {
            events::WM_APP_DIALOG_SHOWN => {
                current_dlg = msg.wParam.0 as isize;
                let cfg = config::Config::load(); // 每次弹窗热加载，CLI 改配置立即生效
                if cfg.auto_popup {
                    let list_view = msg.lParam.0;
                    let program = current_program_of_dialog(HWND(current_dlg as *mut _));
                    folders = data_source::load_recent_folders(&cfg, &usage, program.as_deref());
                    log(&format!(
                        "对话框出现 {:#x}，程序 {}，文件列表 {:#x}，{} 条（全局/程序历史），首项 [{}] {}",
                        current_dlg,
                        program.as_deref().unwrap_or("未知"),
                        list_view,
                        folders.len(),
                        folders.first().map_or("-", |f| f.source),
                        folders.first().map_or("-", |f| f.path.as_str())
                    ));
                    pane.show_expanded(&folders, HWND(list_view as *mut _), &cfg);
                } else {
                    log("自动弹出已关闭，本次不显示");
                }
            }
            events::WM_APP_DIALOG_HIDDEN => {
                current_dlg = 0;
                pane.hide();
            }
            pane::WM_APP_ITEM_CLICKED => {
                let idx = msg.wParam.0;
                let tip: Option<&str> = if let Some(f) = folders.get(idx) {
                    if !std::path::Path::new(&f.path).exists() {
                        data_source::invalidate_exists(&f.path);
                        log(&format!("路径已失效：{}", f.path));
                        Some("路径已失效")
                    } else if current_dlg != 0 {
                        // 有对话框：写入地址栏导航，失败时给可见反馈而非静默。
                        match navigate::navigate_to(current_dlg, &f.path) {
                            navigate::NavResult::Ok => {
                                usage.record(&f.path);
                                log(&format!("跳转 {} -> Ok", f.path));
                                None
                            }
                            navigate::NavResult::Clipboard => {
                                log(&format!("跳转 {} -> Clipboard", f.path));
                                Some("已复制，Ctrl+V 粘贴")
                            }
                            navigate::NavResult::Failed => {
                                log(&format!("跳转 {} -> Failed", f.path));
                                Some("跳转失败，请手动打开")
                            }
                        }
                    } else {
                        // 无对话框（快捷键呼出）：在资源管理器打开。
                        let ok = navigate::open_in_explorer(&f.path);
                        if ok {
                            usage.record(&f.path);
                        }
                        log(&format!("资源管理器打开 {} -> {}", f.path, ok));
                        (!ok).then_some("打开失败，请手动打开")
                    }
                } else {
                    None
                };
                if let Some(t) = tip {
                    pane.show_toast(t);
                } else {
                    pane.hide();
                }
            }
            WM_HOTKEY => {
                if msg.wParam.0 == HOTKEY_EXIT_ID as usize {
                    request_exit("用户退出（Ctrl+Shift+Q）", msg_hwnd, &tray_icon);
                    continue;
                }
                // 无对话框呼出：光标处弹出全局时间线 + 前台程序历史。
                current_dlg = 0;
                let cfg = config::Config::load();
                let program = current_program_of_dialog(unsafe { GetForegroundWindow() });
                folders = data_source::load_recent_folders(&cfg, &usage, program.as_deref());
                log(&format!(
                    "快捷键呼出（前台 {}），{} 条",
                    program.as_deref().unwrap_or("未知"),
                    folders.len()
                ));
                pane.show_at_cursor(&folders, &cfg);
            }
            pane::WM_APP_EXIT => {
                // 浮窗顶栏「×」或 CLI `--exit`：不依赖托盘回调的可靠退出通道。
                request_exit("用户退出（退出指令）", msg_hwnd, &tray_icon);
            }
            m if m == taskbar_created && m != 0 => {
                recreate_tray(&mut tray_icon, msg_hwnd, icon, "TaskbarCreated");
            }
            WM_TIMER if msg.wParam.0 == TIMER_TRAY_CHECK => {
                if tray_icon.as_ref().is_none_or(|t| !t.is_present()) {
                    recreate_tray(&mut tray_icon, msg_hwnd, icon, "自检发现图标缺失");
                }
            }
            WM_TIMER if msg.wParam.0 == TIMER_TRAY_RECT => {
                tray::refresh_rect_cache();
            }
            tray::WM_APP_TRAY_HOOK => {
                // 通知区右键兜底命中；若官方回调刚处理过则忽略，避免重复弹菜单。
                let recent = now_millis().saturating_sub(LAST_TRAY_CB_MS.load(Ordering::Relaxed));
                if recent > 600
                    && let Some(t) = &tray_icon
                {
                    let pt = tray::parse_hook_point(msg.wParam, msg.lParam);
                    log(&format!("托盘右键兜底命中 ({}, {})", pt.x, pt.y));
                    let cmd = t.show_menu(
                        Some(pt),
                        autostart::is_enabled(),
                        config::Config::load().auto_popup,
                    );
                    if let Some(cmd) = cmd {
                        handle_tray_command(
                            cmd,
                            msg_hwnd,
                            &tray_icon,
                            &pane,
                            &mut folders,
                            &mut current_dlg,
                            &usage,
                        );
                    }
                }
            }
            tray::WM_APP_TRAY => {
                LAST_TRAY_CB_MS.store(now_millis(), Ordering::Relaxed);
                let (event, pt) = tray::parse_callback(msg.wParam, msg.lParam);
                // V4 与旧式回调双兼容：Win10/Win11 不同通知区实现均可用。
                // 物理右键状态兜底：Win10 通知区偶发把右键报成 NIN_SELECT/LBUTTONUP，
                // 此时按右键实际状态纠正，避免「右键却弹出备选框」。
                let right_down = (unsafe { GetAsyncKeyState(0x02) } as u16 & 0x8000) != 0;
                log(&format!(
                    "tray cb event={:#x} right_down={} pt={:?}",
                    event, right_down, pt
                ));
                let is_right_click = right_down
                    || event == windows::Win32::UI::WindowsAndMessaging::WM_CONTEXTMENU
                    || event == WM_RBUTTONUP
                    || event == WM_RBUTTONDOWN;
                let is_left_click = !is_right_click
                    && (event == windows::Win32::UI::Shell::NIN_SELECT || event == WM_LBUTTONUP);
                if (is_right_click || is_left_click)
                    && let Some(t) = &tray_icon
                {
                    if is_right_click {
                        // 勾选状态实时读磁盘，避免本地缓存与 config.ini 漂移（CLI 可改）。
                        let cmd = t.show_menu(
                            pt,
                            autostart::is_enabled(),
                            config::Config::load().auto_popup,
                        );
                        if let Some(cmd) = cmd {
                            handle_tray_command(
                                cmd,
                                msg_hwnd,
                                &tray_icon,
                                &pane,
                                &mut folders,
                                &mut current_dlg,
                                &usage,
                            );
                        }
                    } else {
                        // 左键单击托盘：直接呼出浮窗（与 Ctrl+Shift+F 同逻辑）。
                        handle_tray_command(
                            tray::MENU_SHOW,
                            msg_hwnd,
                            &tray_icon,
                            &pane,
                            &mut folders,
                            &mut current_dlg,
                            &usage,
                        );
                    }
                }
            }
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            },
        }
    }

    // 进程结束前注销快捷键（正常退出路径）。
    unsafe {
        let _ = UnregisterHotKey(Some(msg_hwnd), HOTKEY_ID);
        let _ = UnregisterHotKey(Some(msg_hwnd), HOTKEY_EXIT_ID);
    }
}

/// 统一退出：移除托盘图标、注销热键、结束消息循环。
/// 不依赖通知区回调是否到达，保证任何情况下都能正常退出。
fn request_exit(reason: &str, hwnd: HWND, tray_icon: &Option<tray::Tray>) {
    log(reason);
    if let Some(t) = tray_icon {
        t.remove();
    }
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_EXIT_ID);
        PostQuitMessage(0);
    }
}

/// 查找运行中的主消息窗口（供 CLI `--exit` 投递退出消息）。
fn find_running_msg_window() -> Option<HWND> {
    let cls = HSTRING::from("RecentFolderDockMsgWindow");
    unsafe { FindWindowW(PCWSTR(cls.as_ptr()), None) }.ok()
}

/// 取指定窗口所属进程的可执行文件名（如 `QQ.exe`）。
/// 仅用于「第二组：当前程序上次目录历史」兜底，不参与全局实时时间线排序。
fn current_program_of_dialog(hwnd: HWND) -> Option<String> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
    if pid == 0 {
        return None;
    }
    let proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            proc,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &raw mut len,
        )
    }
    .is_ok();
    unsafe {
        let _ = CloseHandle(proc);
    }
    if !ok {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    Path::new(&full)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
}

/// 重建托盘图标：先 Drop 旧标识，再按官方顺序重新 NIM_ADD + NIM_SETVERSION。
fn recreate_tray(slot: &mut Option<tray::Tray>, hwnd: HWND, icon: HICON, reason: &str) {
    *slot = None;
    *slot = tray::Tray::create(hwnd, icon);
    log(&format!(
        "托盘图标重建（{reason}）-> {}",
        if slot.is_some() { "OK" } else { "失败" }
    ));
}

/// 创建命名互斥量，保证单实例。返回 Some(句柄) 表示可继续启动；
/// 返回 None 表示已有实例在运行（或无法创建互斥量），应直接退出。
fn acquire_single_instance() -> Option<HANDLE> {
    let name = HSTRING::from("RecentFolderDock_SingleInstance");
    let handle = unsafe { CreateMutexW(None, true, PCWSTR(name.as_ptr())) }.ok()?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return None;
    }
    Some(handle)
}

/// 托盘菜单命令统一处理（菜单由 `TPM_RETURNCMD` 直接返回 ID，不再经 WM_COMMAND 重入）。
fn handle_tray_command(
    cmd: usize,
    hwnd: HWND,
    tray_icon: &Option<tray::Tray>,
    pane: &pane::Pane,
    folders: &mut Vec<data_source::RecentFolder>,
    current_dlg: &mut isize,
    usage: &config::UsageStore,
) {
    match cmd {
        tray::MENU_SHOW => {
            // 托盘呼出：与热键同一逻辑（无对话框，光标处弹出）。
            *current_dlg = 0;
            let cfg = config::Config::load();
            let program = current_program_of_dialog(unsafe { GetForegroundWindow() });
            *folders = data_source::load_recent_folders(&cfg, usage, program.as_deref());
            log(&format!("托盘呼出，{} 条", folders.len()));
            pane.show_at_cursor(folders, &cfg);
        }
        tray::MENU_AUTO_POPUP => {
            // 以磁盘配置为准再取反：CLI 刚改过的值不会被旧缓存覆盖。
            let mut cfg = config::Config::load();
            cfg.auto_popup = !cfg.auto_popup;
            let _ = cfg.save();
            log(&format!(
                "自动弹出 -> {}",
                if cfg.auto_popup { "开" } else { "关" }
            ));
        }
        tray::MENU_AUTOSTART => {
            let now_on = if autostart::is_enabled() {
                autostart::disable();
                false
            } else {
                autostart::enable();
                true
            };
            log(&format!("开机自启 -> {}", if now_on { "开" } else { "关" }));
        }
        tray::MENU_EXIT => {
            request_exit("用户退出（托盘菜单）", hwnd, tray_icon);
        }
        _ => {}
    }
}

/// 运行时自检（`--check`）：收集版本 / MRU / 自启 / 日志等信息，弹窗 + 写日志。
fn run_self_check() {
    let cfg = config::Config::load();
    let usage = config::UsageStore::load();
    let folders = data_source::load_recent_folders(&cfg, &usage, None);
    let mut lines = vec![
        format!("最近文件夹快跳 v{}", env!("CARGO_PKG_VERSION")),
        format!("最近文件夹：{} 条", folders.len()),
        format!(
            "开机自启：{}",
            if autostart::is_enabled() {
                "已开启"
            } else {
                "未开启"
            }
        ),
        format!(
            "日志：{}",
            log_path().unwrap_or_else(|| "（不可用）".to_string())
        ),
        String::new(),
        "最近访问（前 5 条）：".to_string(),
    ];
    for (i, f) in folders.iter().take(5).enumerate() {
        lines.push(format!("  {}. {}", i + 1, f.path));
    }
    let text = lines.join("\n");

    log(&format!("自检：\n{}", text));
    let title = HSTRING::from("最近文件夹快跳 · 自检");
    let body = HSTRING::from(&text);
    unsafe {
        let _ = MessageBoxW(None, &body, &title, MB_OK);
    }
}

/// 加载程序图标（build.rs 注入的 id=1 主图标），失败退回系统默认应用图标。
///
/// `PCWSTR(1usize as *const u16)` 是 MAKEINTRESOURCE 惯用法（资源 ID 1），
/// 并非悬垂指针，故局部允许 `manual_dangling_ptr`。
#[allow(clippy::manual_dangling_ptr)]
fn load_app_icon(hinstance: HINSTANCE) -> HICON {
    if let Ok(icon) = unsafe { LoadIconW(Some(hinstance), PCWSTR(1usize as *const u16)) } {
        return icon;
    }
    // IDI_APPLICATION = 32512
    unsafe { LoadIconW(None, PCWSTR(32512usize as *const u16)) }.unwrap_or_default()
}

fn create_msg_window(hinstance: HINSTANCE) -> Option<HWND> {
    let class_name = HSTRING::from("RecentFolderDockMsgWindow");

    let wc = WNDCLASSW {
        style: WNDCLASS_STYLES(0),
        lpfnWndProc: Some(msg_window_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: HICON::default(),
        hCursor: HCURSOR::default(),
        hbrBackground: HBRUSH::default(),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
    };
    unsafe {
        let _ = RegisterClassW(&wc);
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            &class_name,
            &class_name,
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
        .ok()
    }
}

unsafe extern "system" fn msg_window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // 无条件首行日志：定位「消息到底有没有到消息窗口」（仅低频消息，开销可忽略）。
    log(&format!(
        "win msg={:#x} w={:#x} l={:#x}",
        msg, wparam.0, lparam.0
    ));
    match msg {
        WM_SETTINGCHANGE => {
            pane::refresh_theme_global();
            LRESULT(0)
        }
        WM_DESTROY => unsafe {
            PostQuitMessage(0);
            LRESULT(0)
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// 写日志到 %LOCALAPPDATA%\RecentFolderDock\rfd.log（滚动追加 + 1MB 截断）。
pub(crate) fn log(s: &str) {
    use std::io::Write;
    const LOG_MAX: u64 = 1_000_000;
    let Some(path) = log_path() else { return };
    // 超过 1MB：保留后半段（从完整行开始），防止常驻进程日志无限膨胀。
    if let Ok(meta) = std::fs::metadata(&path)
        && meta.len() > LOG_MAX
        && let Ok(old) = std::fs::read(&path)
    {
        let tail = &old[old.len() / 2..];
        let start = tail
            .iter()
            .position(|&b| b == b'\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let _ = std::fs::write(&path, &tail[start..]);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "[{}] {}", now(), s);
    }
}

fn log_path() -> Option<String> {
    Some(
        config::data_dir()?
            .join("rfd.log")
            .to_string_lossy()
            .into_owned(),
    )
}

/// CLI 子命令（AI 管理接口）：返回 Some(是否成功) 表示已处理并退出；None 表示正常启动 GUI。
/// GUI 子系统无 stdout，所有文本输出写 `cli_result.txt`，AI 直接读文件即可。
fn run_cli(cmd: &str, arg: Option<&str>) -> Option<bool> {
    let mut cfg = config::Config::load();
    let usage = config::UsageStore::load();
    let (ok, out) = match cmd {
        "--exit" => match find_running_msg_window() {
            Some(hwnd) => {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), pane::WM_APP_EXIT, WPARAM(0), LPARAM(0));
                }
                (true, "退出指令已发送".to_string())
            }
            None => (false, "未找到运行中的实例".to_string()),
        },
        "--check" => {
            run_self_check();
            (true, "自检完成（弹窗已显示）".to_string())
        }
        "--list" => {
            // 与浮窗完全同源（同一分组、同一排序、同一列表），AI 验收直接读 cli_result.txt。
            // 可传程序名：`--list QQ.exe`，用于核对第二组「当前程序历史」。
            data_source::refresh_mru_cache();
            let prog = arg.filter(|s| !s.is_empty());
            let folders = data_source::load_recent_folders(&cfg, &usage, prog);
            let now = config::now_secs();
            let mut lines = vec![format!(
                "共 {} 条（全局时间线 → 程序历史{}）；collapse_ms={}",
                folders.len(),
                prog.map_or(String::new(), |p| format!("：{p}")),
                cfg.collapse_ms
            )];
            for (i, f) in folders.iter().enumerate() {
                let when = match f.source {
                    "window" | "pinned" => format!("{}s前", now.saturating_sub(f.accessed)),
                    _ => format!("MRU#{}", u64::MAX.saturating_sub(f.accessed)),
                };
                lines.push(format!(
                    "{}\t[G{}][{}]\t{}\t{}\t{:.2}",
                    i + 1,
                    f.group,
                    f.source,
                    f.path,
                    when,
                    usage.score(&f.path, now)
                ));
            }
            (true, lines.join("\n"))
        }
        "--diag" => {
            data_source::refresh_mru_cache();
            (true, data_source::diagnose())
        }
        "--stats" => {
            let mut lines = vec![format!("共 {} 条统计", usage.entries.len())];
            for (p, (c, t)) in &usage.entries {
                lines.push(format!("{c}\t{t}\t{p}"));
            }
            (true, lines.join("\n"))
        }
        "--pin" | "--ban" | "--unpin" | "--unban" => {
            if let Some(p) = arg {
                let list = match cmd {
                    "--pin" => &mut cfg.pinned,
                    "--ban" => &mut cfg.banned,
                    "--unpin" => &mut cfg.pinned,
                    _ => &mut cfg.banned,
                };
                if cmd.starts_with("--un") {
                    list.retain(|x| !x.eq_ignore_ascii_case(p));
                } else if !list.iter().any(|x| x.eq_ignore_ascii_case(p)) {
                    list.push(p.to_string());
                }
                let ok = cfg.save();
                (
                    ok,
                    format!("{cmd} {p} -> {}", if ok { "OK" } else { "写入失败" }),
                )
            } else {
                (false, format!("用法：{cmd} <路径>"))
            }
        }
        "--reset-stats" => {
            let ok = config::UsageStore::default().save();
            (
                ok,
                format!("统计已清空 -> {}", if ok { "OK" } else { "写入失败" }),
            )
        }
        "--set" => {
            if let Some(kv) = arg
                && let Some((k, v)) = kv.split_once('=')
            {
                match cfg.set(k, v) {
                    Ok(()) => (true, format!("{k}={v} -> OK")),
                    Err(e) => (false, e),
                }
            } else {
                (false, "用法：--set <键>=<值>".to_string())
            }
        }
        _ => return None,
    };
    if let Some(dir) = config::data_dir() {
        let _ = std::fs::write(dir.join("cli_result.txt"), &out);
    }
    Some(ok)
}

/// 简单时间戳（东八区近似，避免额外依赖）。
fn now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let secs = secs % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        (secs / 3600 + 8) % 24,
        (secs % 3600) / 60,
        secs % 60
    )
}
