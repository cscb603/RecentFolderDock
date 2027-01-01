//! 展示层：迷你浮窗（`WS_EX_TOOLWINDOW|NOACTIVATE`，不抢焦点、不占任务栏）。
//!
//! 深/浅色科技感 GDI 自绘（参考 Windows 11 Fluent Design 官方数值 + Raycast/Alfred 等
//! 主流 launcher 的共性设计规律），彻底替换早期「原生 ListBox 土方框」：
//! - 三态交互：列表（展开）⇄ 胶囊条（收起）⇄ 隐藏；
//!   * 文件对话框出现 → 直接展开列表（正常使用，不打断）；
//!   * 无操作超时（cfg.collapse_ms，默认 30 秒）→ 自动缩成一条扁扁的胶囊贴附对话框边缘；
//!   * 点胶囊 → 重新展开；点列表顶栏的彩色小横条 → 手动收起；对话框关闭 → 彻底隐藏。
//! - 胶囊条：短短圆润的扁胶囊 + accent 底色（定格显示，无常驻重绘开销）；
//! - 跟随系统深浅色（读 `AppsUseLightTheme`），两套配色 token 白天/晚上自动切换；
//! - 顶栏分区 + 斑马纹（交替行底色）+ 两行式条目，主标题/副标题/序号三级层次；
//! - 序号与主标题同一水平基线对齐、留出间距；hover / 最近项 accent 高亮；
//! - 父路径过长时按实测像素宽做中间省略（`C:\…\末尾名`），保住尾部目录名；
//! - 8px 圆角 + 系统投影，`CLEARTYPE_NATURAL_QUALITY` 自然抗锯齿，双缓冲自绘；
//! - Per-Monitor V2 DPI 感知 + 显示器工作区智能定位（不超屏、不遮挡、自动翻转）。

use std::sync::Mutex;

use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC,
    CreateFontW, CreatePen, CreateRoundRectRgn, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH,
    DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE,
    DT_TOP, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint, FONT_QUALITY, FillRect,
    GetMonitorInfoW, GetStockObject, GetTextExtentPoint32W, HBRUSH, HDC, HFONT, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, NULL_BRUSH, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, PS_SOLID, RoundRect, SRCCOPY, SelectObject, SetBkMode, SetTextColor, SetWindowRgn,
    TRANSPARENT,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DROPSHADOW, CreateWindowExW, DefWindowProcW, GetClientRect, GetCursorPos, GetWindowRect,
    HCURSOR, HICON, HWND_TOPMOST, KillTimer, MA_NOACTIVATE, PostMessageW, RegisterClassW, SW_HIDE,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SendMessageW, SetTimer, SetWindowPos, ShowWindow, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_PAINT, WM_TIMER, WNDCLASS_STYLES, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{HSTRING, PCWSTR};

use crate::data_source::{GROUP_PROGRAM, RecentFolder};

/// 自定义消息：用户点击了浮窗第 N 项（wParam = 索引）。
pub const WM_APP_ITEM_CLICKED: u32 = 0x8000 + 3;
/// 自定义消息：用户点击了浮窗顶栏「×」，请求退出程序（不依赖托盘回调）。
pub const WM_APP_EXIT: u32 = 0x8000 + 5;
/// `WM_MOUSELEAVE`（值 675，硬编码避免额外引入 `Win32_UI_Controls` feature）。
const WM_MOUSELEAVE: u32 = 0x02A3;

// —— 定时器 id ——
const TIMER_COLLAPSE: usize = 1; // 无操作自动收起
const TIMER_TOAST: usize = 3; // 顶栏临时提示（打开失败等反馈）
const TIMER_PILL_IDLE: usize = 7; // 无锚点胶囊闲置自动隐藏（pill_hide_secs 可配）

// —— 布局常量（逻辑像素，@96dpi 基准，运行时按 DPI 缩放）——
const PANE_W: i32 = 300; // 列表宽度
const HEADER_H: i32 = 26; // 顶栏高度
const ITEM_H: i32 = 38; // 每行高度（两行式：主标题 + 副标题）
const BOTTOM_PAD: i32 = 4; // 列表底部留白
const PAD_X: i32 = 12; // 左右内边距
const NUM_W: i32 = 20; // 序号列宽
const NUM_GAP: i32 = 6; // 序号与文字列间距
const MAX_VISIBLE: usize = 8; // 最多显示条目数（超出截断）
const RADIUS: i32 = 8; // 列表圆角半径
const GAP: i32 = 6; // 浮窗与锚点的间距
const SCREEN_MARGIN: i32 = 8; // 屏幕工作区边缘留白

const FONT_MAIN_PX: i32 = 12; // 主标题字号
const FONT_SUB_PX: i32 = 11; // 副标题字号

// —— 胶囊条（收起态）尺寸：宽度按文字实测自适应，保证标签完整不裁切 ——
const PILL_MIN_W: i32 = 116; // 胶囊最小宽度
const PILL_PAD_X: i32 = 18; // 胶囊左右内边距
const PILL_H: i32 = 26; // 胶囊高度（舒适可读，不扁细）
const PILL_RADIUS: i32 = 13; // 胶囊圆角（= 高的一半，标准胶囊形）

// —— 收起把手（列表顶栏右侧的彩色小横条）+ 退出按钮「×」——
const HANDLE_W: i32 = 16; // 把手宽
const HANDLE_H: i32 = 4; // 把手高（扁横条）
const EXIT_W: i32 = 22; // 顶栏「×」退出按钮宽度

/// 浮窗三态。
const MODE_HIDDEN: u8 = 0;
const MODE_PILL: u8 = 1;
const MODE_LIST: u8 = 2;

/// 配色方案：深浅色各一套，`rgb()` 已在编译期转成 COLORREF。
struct Theme {
    bg: COLORREF,        // 列表底色（偶数行）
    row_alt: COLORREF,   // 交替行底色（奇数行，斑马纹）
    header_bg: COLORREF, // 顶栏分区底色
    hover: COLORREF,     // hover 高亮（accent 淡色）
    border: COLORREF,    // 1px 描边
    text: COLORREF,      // 主标题
    sub: COLORREF,       // 副标题
    faint: COLORREF,     // 弱提示
    accent: COLORREF,    // 序号 / 强调
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | ((g as u32) << 8) | ((b as u32) << 16))
}

/// 深色主题（Fluent 深色底 + Win11 浅蓝 accent）。
const DARK: Theme = Theme {
    bg: rgb(0x20, 0x20, 0x20),
    row_alt: rgb(0x24, 0x24, 0x24),
    header_bg: rgb(0x1A, 0x1A, 0x1A),
    hover: rgb(0x2A, 0x34, 0x3D),
    border: rgb(0x33, 0x33, 0x33),
    text: rgb(0xFF, 0xFF, 0xFF),
    sub: rgb(0xC5, 0xC5, 0xC5),
    faint: rgb(0x8A, 0x8A, 0x8A),
    accent: rgb(0x4C, 0xC2, 0xFF),
};

/// 浅色主题（Fluent 浅色底 + Win11 深蓝 accent）。
const LIGHT: Theme = Theme {
    bg: rgb(0xFF, 0xFF, 0xFF),
    row_alt: rgb(0xF4, 0xF4, 0xF4),
    header_bg: rgb(0xED, 0xED, 0xED),
    hover: rgb(0xE1, 0xF0, 0xFB),
    border: rgb(0xE0, 0xE0, 0xE0),
    text: rgb(0x1A, 0x1A, 0x1A),
    sub: rgb(0x6E, 0x6E, 0x6E),
    faint: rgb(0x9A, 0x9A, 0x9A),
    accent: rgb(0x00, 0x78, 0xD4),
};

/// 主窗口句柄（Post 消息目标）。
static OWNER_HWND: Mutex<isize> = Mutex::new(0);
static PANE_HWND: Mutex<isize> = Mutex::new(0);

/// 浮窗可变状态（窗口过程在单线程内读写，Mutex 仅满足静态共享约束）。
struct State {
    items: Vec<String>,  // 当前展示的路径列表（与点击索引一一对应）
    groups: Vec<u8>,     // 每条的分组（0 = 全局时间线，1 = 当前程序历史）
    hover: isize,        // 当前悬停行（-1 = 无）
    scale: f32,          // DPI 缩放因子（= DPI / 96.0）
    dark: bool,          // 当前是否深色主题
    font_main: isize,    // 主标题字体句柄（0 = 未创建）
    font_sub: isize,     // 副标题字体句柄（0 = 未创建）
    font_scale: f32,     // 字体当前对应的 DPI 缩放（变化才重建，避免每弹一次都重建）
    mode: u8,            // 三态：MODE_HIDDEN / MODE_PILL / MODE_LIST
    anchor: Anchor,      // 定位锚点（展开/收起共用，贴附文件列表下方）
    toast: String,       // 顶栏临时提示（非空时替换标题）
    collapse_ms: u32,    // 展开列表无操作自动收起毫秒数（cfg.collapse_ms）
    pill_hide_secs: u32, // 无锚点胶囊闲置隐藏秒数（0 = 不隐藏）
}
static STATE: Mutex<State> = Mutex::new(State {
    items: Vec::new(),
    groups: Vec::new(),
    hover: -1,
    scale: 1.0,
    dark: true,
    font_main: 0,
    font_sub: 0,
    font_scale: 0.0,
    mode: MODE_HIDDEN,
    anchor: Anchor {
        left: 0,
        top: 0,
        bottom: 0,
    },
    toast: String::new(),
    collapse_ms: 30_000,
    pill_hide_secs: 30,
});

/// 取全局状态锁：即使某线程 panic 导致锁 poison 也恢复内容，避免整个 UI 永久卡死。
fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// 定位锚点：浮窗优先贴附其下、空间不足翻其上的区域。
#[derive(Clone, Copy)]
struct Anchor {
    left: i32,
    top: i32,
    bottom: i32,
}

pub struct Pane {
    hwnd: HWND,
}

impl Pane {
    pub fn create(owner: HWND, hinstance: HINSTANCE) -> Option<Self> {
        *OWNER_HWND.lock().unwrap() = owner.0 as isize;

        let class_name = HSTRING::from("RecentFolderDockPane");
        let wc = WNDCLASSW {
            // CS_DROPSHADOW：系统给浮窗加投影，替代原生方框的生硬感。
            style: WNDCLASS_STYLES(CS_DROPSHADOW.0),
            lpfnWndProc: Some(pane_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: HICON::default(),
            hCursor: HCURSOR::default(),
            // 自绘背景，无需系统画刷（null brush）。
            hbrBackground: HBRUSH::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                &class_name,
                &class_name,
                WS_POPUP,
                0,
                0,
                PANE_W,
                HEADER_H + ITEM_H + BOTTOM_PAD,
                None,
                None,
                Some(hinstance),
                None,
            )
            .ok()?
        };

        *PANE_HWND.lock().unwrap() = hwnd.0 as isize;
        Some(Self { hwnd })
    }

    /// 文件对话框出现 → 直接展开列表（正常使用，不打断）。
    pub fn show_expanded(
        &self,
        folders: &[RecentFolder],
        list_view: HWND,
        cfg: &crate::config::Config,
    ) {
        fill(folders, cfg);
        let anchor = window_rect(list_view);
        {
            let mut st = state();
            st.anchor = anchor;
            st.mode = MODE_LIST;
        }
        place_list(self.hwnd, folders.len());
        start_collapse_timer(self.hwnd);
        kill_timer(self.hwnd, TIMER_PILL_IDLE);
    }

    /// 快捷键呼出：在光标右下方直接展开列表（光标即锚点）。
    pub fn show_at_cursor(&self, folders: &[RecentFolder], cfg: &crate::config::Config) {
        fill(folders, cfg);
        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };
        let anchor = Anchor {
            left: pt.x + 8,
            top: pt.y,
            bottom: pt.y,
        };
        {
            let mut st = state();
            st.anchor = anchor;
            st.mode = MODE_LIST;
        }
        place_list(self.hwnd, folders.len());
        start_collapse_timer(self.hwnd);
        kill_timer(self.hwnd, TIMER_PILL_IDLE);
    }

    /// 顶栏临时提示（打开失败等反馈），2.5 秒后自动恢复标题。
    pub fn show_toast(&self, text: &str) {
        {
            let mut st = state();
            st.toast = text.to_string();
        }
        start_timer(self.hwnd, TIMER_TOAST, 2500);
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// 彻底隐藏（文件对话框关闭时调用）。
    pub fn hide(&self) {
        hide_window(self.hwnd);
    }
}

/// 系统深浅色切换时实时刷新（WM_SETTINGCHANGE 由 SendMessage 直达 WndProc）。
pub fn refresh_theme_global() {
    let dark = system_uses_dark_mode();
    let mut st = state();
    if st.dark != dark {
        st.dark = dark;
        let h = *PANE_HWND.lock().unwrap();
        drop(st);
        if h != 0 {
            unsafe {
                let _ = InvalidateRect(Some(HWND(h as *mut _)), None, false);
            }
        }
    }
}

// —— 展示层自由函数（供 Pane 方法与 pane_proc 共用，避免重复持有 self）——

/// 刷新条目列表 + 同步系统深浅色主题与本次热加载的收起配置。
fn fill(folders: &[RecentFolder], cfg: &crate::config::Config) {
    let mut st = state();
    st.items = folders.iter().map(|f| f.path.clone()).collect();
    st.groups = folders.iter().map(|f| f.group).collect();
    st.hover = -1;
    st.dark = system_uses_dark_mode();
    st.collapse_ms = cfg.collapse_ms;
    st.pill_hide_secs = cfg.pill_hide_secs;
}

/// 按当前配置启动「无操作自动收起」计时器（唯一入口，杜绝硬编码）。
fn start_collapse_timer(hwnd: HWND) {
    let ms = state().collapse_ms;
    start_timer(hwnd, TIMER_COLLAPSE, ms);
}

/// 取窗口屏幕矩形（锚点）。
fn window_rect(hwnd: HWND) -> Anchor {
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok() {
        Anchor {
            left: rc.left,
            top: rc.top,
            bottom: rc.bottom,
        }
    } else {
        Anchor {
            left: 0,
            top: 0,
            bottom: 0,
        }
    }
}

/// 展开成列表：定位 + 尺寸 + 圆角 + 字体 + 智能避让。
fn place_list(hwnd: HWND, n: usize) {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let scale = dpi as f32 / 96.0;
    let w = (PANE_W as f32 * scale) as i32;
    let vis = n.clamp(1, MAX_VISIBLE);
    let h = ((HEADER_H + vis as i32 * ITEM_H + BOTTOM_PAD) as f32 * scale) as i32;

    rebuild_fonts(scale);

    {
        let mut st = state();
        st.scale = scale;
    }

    let anchor = state().anchor;
    let (x, y) = smart_position(anchor, w, h, scale);

    set_window(hwnd, x, y, w, h, scale, RADIUS);
}

/// 胶囊标签：完整显示标题与条数，不用接入点/数字串。
fn pill_label() -> String {
    format!("最近文件夹 · {} 条", state().items.len())
}

/// 按当前字体实测文字像素宽（中英文混排不靠字符数估算）。
fn measure_text_width(text: &str, font: isize) -> i32 {
    if font == 0 || text.is_empty() {
        return 0;
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut size = SIZE::default();
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return 0;
        }
        let _ = SelectObject(dc, HFONT(font as *mut _).into());
        let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
        let _ = DeleteDC(dc);
    }
    size.cx
}

/// 收成胶囊条：按标签实测宽度自适应，实心圆角、文字完整不裁切。
fn place_pill(hwnd: HWND) {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let scale = dpi as f32 / 96.0;
    rebuild_fonts(scale);
    let font = state().font_sub;
    let label = pill_label();
    let text_w = measure_text_width(&label, font);
    let pad = ((PILL_PAD_X as f32 * scale).round() as i32).max(4);
    let w = (text_w + pad * 2).max((PILL_MIN_W as f32 * scale).round() as i32);
    let h = (PILL_H as f32 * scale).round() as i32;

    {
        let mut st = state();
        st.scale = scale;
    }

    let anchor = state().anchor;
    let (x, y) = smart_position(anchor, w, h, scale);

    set_window(hwnd, x, y, w, h, scale, PILL_RADIUS);
}

/// 统一执行 SetWindowPos（位置/尺寸）+ SetWindowRgn（圆角裁剪）+ 强制重绘。
fn set_window(hwnd: HWND, x: i32, y: i32, w: i32, h: i32, scale: f32, radius: i32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        // 圆角裁剪：SetWindowRgn 接管区域句柄，勿手动 DeleteObject。
        let r = (radius as f32 * scale * 2.0) as i32;
        let rgn = CreateRoundRectRgn(0, 0, w, h, r, r);
        let _ = SetWindowRgn(hwnd, Some(rgn), true);
        // 窗口类 hbrBackground=NULL：改尺寸后必须主动重绘，否则残留旧列表像素呈透明底。
        let _ = InvalidateRect(Some(hwnd), None, true);
        let _ = SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
    }
}

/// 从胶囊展开回列表（点击胶囊时）。
fn expand_from_pill(hwnd: HWND) {
    let n = state().items.len();
    {
        let mut st = state();
        st.mode = MODE_LIST;
    }
    place_list(hwnd, n);
    kill_timer(hwnd, TIMER_PILL_IDLE);
    start_collapse_timer(hwnd);
}

/// 列表 → 胶囊（手动收起 / 超时自动收起）。
fn collapse(hwnd: HWND) {
    let secs = {
        let mut st = state();
        st.mode = MODE_PILL;
        st.hover = -1;
        st.pill_hide_secs
    };
    place_pill(hwnd);
    kill_timer(hwnd, TIMER_COLLAPSE);
    // 胶囊定格显示（无常驻呼吸重绘，零 idle 开销）；无锚点胶囊按配置闲置自动隐藏。
    let anchored = {
        let st = state();
        st.anchor.bottom > st.anchor.top
    };
    if secs > 0 && !anchored {
        start_timer(hwnd, TIMER_PILL_IDLE, secs * 1000);
    }
}

/// 彻底隐藏浮窗（闲置到期 / 对话框关闭时调用）。
fn hide_window(hwnd: HWND) {
    kill_timer(hwnd, TIMER_COLLAPSE);
    kill_timer(hwnd, TIMER_TOAST);
    kill_timer(hwnd, TIMER_PILL_IDLE);
    {
        let mut st = state();
        st.mode = MODE_HIDDEN;
        st.hover = -1;
        st.toast.clear();
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// 无锚点胶囊闲置隐藏到期：鼠标停在胶囊上/正在收放则续期，否则隐藏。
fn on_pill_idle(hwnd: HWND) {
    let (secs, anchored, hover) = {
        let st = state();
        (
            st.pill_hide_secs,
            st.anchor.bottom > st.anchor.top,
            st.hover,
        )
    };
    if secs > 0 && !anchored {
        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };
        let mut rc = RECT::default();
        let _ = unsafe { GetWindowRect(hwnd, &mut rc) };
        let cursor_in = pt.x >= rc.left && pt.x <= rc.right && pt.y >= rc.top && pt.y <= rc.bottom;
        if hover != -1 || cursor_in {
            start_timer(hwnd, TIMER_PILL_IDLE, secs * 1000);
        } else {
            hide_window(hwnd);
        }
    }
}

fn start_timer(hwnd: HWND, id: usize, ms: u32) {
    unsafe {
        let _ = SetTimer(Some(hwnd), id, ms, None);
    }
}

fn kill_timer(hwnd: HWND, id: usize) {
    unsafe {
        let _ = KillTimer(Some(hwnd), id);
    }
}

/// 读取系统「应用浅色/深色」设置：`AppsUseLightTheme` = 0 表示深色。
/// 读不到（极少见）时默认深色，保持本工具的深色科技感基调。
fn system_uses_dark_mode() -> bool {
    let subkey = HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value = HSTRING::from("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &subkey,
            &value,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut std::ffi::c_void),
            Some(&mut size),
        )
    };
    err.0 != 0 || data == 0
}

/// 智能定位：基于锚点所在显示器工作区，水平 clamp + 垂直不足自动翻转，边缘留白。
fn smart_position(anchor: Anchor, w: i32, h: i32, scale: f32) -> (i32, i32) {
    let margin = (SCREEN_MARGIN as f32 * scale) as i32;
    let gap = (GAP as f32 * scale) as i32;

    // 取锚点所在显示器的工作区（排除任务栏）。
    let pt = POINT {
        x: anchor.left,
        y: anchor.bottom,
    };
    let monitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let ok = unsafe { GetMonitorInfoW(monitor, &mut mi) };
    // 兜底（极少走到）：主屏 1920×1080，工作区高约 1040。
    let work = if ok.0 != 0 {
        mi.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        }
    };

    // 水平：左对齐锚点，收进工作区（浮窗过宽时贴左边缘，不 panic）。
    let left_bound = work.left + margin;
    let right_bound = (work.right - margin - w).max(left_bound);
    let x = anchor.left.clamp(left_bound, right_bound);

    // 垂直：优先锚点下方，空间不足翻上方，仍不足贴工作区底部。
    let top_bound = work.top + margin;
    let bottom_bound = (work.bottom - margin - h).max(top_bound);
    let mut y = anchor.bottom + gap;
    if y + h > work.bottom - margin {
        y = anchor.top - gap - h;
        if y < top_bound {
            y = bottom_bound;
        }
    }
    (x, y.clamp(top_bound, bottom_bound))
}

/// 拆分路径为（文件夹名, 父路径）。根盘符如 `C:\` 单独处理。
fn split_path(path: &str) -> (String, String) {
    let trimmed = path.trim_end_matches(['\\', '/']);
    if trimmed.len() == 2 && trimmed.as_bytes().get(1) == Some(&b':') {
        return (format!("{trimmed}\\"), String::new());
    }
    match trimmed.rsplit_once(['\\', '/']) {
        Some((parent, name)) => (name.to_string(), parent.to_string()),
        None => (trimmed.to_string(), String::new()),
    }
}

/// 像素级中间省略：过长时保留「开头…结尾」，尾段优先（确保看到最后一级目录名）。
///
/// 用 `GetTextExtentPoint32W` 按当前字体实测像素宽，而不是按字符数估算：
/// 中文字符约为 ASCII 两倍宽，旧的「36 字符阈值 + DT_END_ELLIPSIS」在 300px
/// 浮窗里会把中文长路径的尾部截掉（只见 `F:\…\手机摄影课宣传_作业急…`）。
/// 若尾段内部含路径分隔符，向前对齐到分隔符后，尽量完整显示最后一级目录。
fn draw_text_middle(
    hdc: HDC,
    text: &str,
    rect: RECT,
    color: COLORREF,
    font: isize,
    format: DRAW_TEXT_FORMAT,
) {
    if font == 0 {
        return;
    }
    let avail = rect.right - rect.left;
    if avail <= 0 {
        return;
    }
    let chars: Vec<char> = text.chars().collect();
    let ell: Vec<u16> = "…".encode_utf16().collect();
    let encode = |range: std::ops::Range<usize>| -> Vec<u16> {
        let s: String = chars[range].iter().collect();
        s.encode_utf16().collect()
    };

    unsafe {
        let _ = SelectObject(hdc, HFONT(font as *mut _).into());
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, color);
        let measure = |u: &[u16]| -> i32 {
            let mut sz = SIZE::default();
            if u.is_empty() || GetTextExtentPoint32W(hdc, u, &mut sz).0 == 0 {
                0
            } else {
                sz.cx
            }
        };

        let mut wide: Vec<u16> = text.encode_utf16().collect();
        if measure(&wide) <= avail {
            let mut r = rect;
            let _ = DrawTextW(hdc, &mut wide, &mut r, format);
            return;
        }

        let budget = avail - measure(&ell);
        if budget <= 0 {
            let mut r = rect;
            let mut e = ell.clone();
            let _ = DrawTextW(hdc, &mut e, &mut r, format);
            return;
        }

        // 头约 35%、尾约 65%；二分找能放下的最大总保留字符数。
        let fits = |keep: usize| -> bool {
            let head = keep * 35 / 100;
            let tail = keep - head;
            if head == 0 || tail == 0 {
                return false;
            }
            measure(&encode(0..head)) + measure(&encode(chars.len() - tail..chars.len())) <= budget
        };
        let (mut lo, mut hi, mut best) = (2usize, chars.len(), 1usize);
        while lo <= hi {
            let mid = (lo + hi) / 2;
            if fits(mid) {
                best = mid;
                lo = mid + 1;
            } else {
                hi = mid - 1;
            }
        }
        let head = (best * 35 / 100).max(1);
        let tail = best.saturating_sub(head).max(1);
        let mut tail_start = chars.len().saturating_sub(tail);
        // 尾段若从目录名中间开始，向前对齐到最近的路径分隔符之后。
        if let Some(k) = chars[tail_start..]
            .iter()
            .rposition(|&c| c == '\\' || c == '/')
            && tail_start + k + 1 < chars.len()
        {
            tail_start += k + 1;
        }
        wide = encode(0..head.min(chars.len()));
        wide.extend_from_slice(&ell);
        wide.extend_from_slice(&encode(tail_start..chars.len()));
        let mut r = rect;
        let _ = DrawTextW(hdc, &mut wide, &mut r, format);
    }
}

/// 按 DPI 缩放重建主/副字体（微软雅黑 UI，主 Medium、副 Regular，自然 ClearType 抗锯齿）。
fn rebuild_fonts(scale: f32) {
    let main_h = -(FONT_MAIN_PX as f32 * scale).round() as i32;
    let sub_h = -(FONT_SUB_PX as f32 * scale).round() as i32;
    let family = HSTRING::from("Microsoft YaHei UI");
    // CLEARTYPE_NATURAL_QUALITY（自然宽度 ClearType，值 6），比 CLEARTYPE_QUALITY 更锐利。
    let quality = FONT_QUALITY(6);

    unsafe {
        let mut st = state();
        // 快速路径：DPI 未变且字体已建，直接复用（避免每弹一次都重建字体）。
        if (st.font_scale - scale).abs() < 0.001 && st.font_main != 0 {
            return;
        }
        st.font_scale = scale;
        // 释放旧字体。
        if st.font_main != 0 {
            let _ = DeleteObject(HFONT(st.font_main as *mut _).into());
            st.font_main = 0;
        }
        if st.font_sub != 0 {
            let _ = DeleteObject(HFONT(st.font_sub as *mut _).into());
            st.font_sub = 0;
        }

        let make = |height: i32, weight: i32| {
            CreateFontW(
                height,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                quality,
                DEFAULT_PITCH.0 as u32,
                &family,
            )
        };
        let main = make(main_h, 500); // FW_MEDIUM（轻半粗，避免 Semibold 小字号发糊）
        let sub = make(sub_h, 400); // FW_NORMAL
        if !main.is_invalid() {
            st.font_main = main.0 as isize;
        }
        if !sub.is_invalid() {
            st.font_sub = sub.0 as isize;
        }
    }
}

/// 用指定字体在矩形内绘制一段文字（透明背景）。
fn draw_text(
    hdc: HDC,
    text: &str,
    rect: RECT,
    color: COLORREF,
    font: isize,
    format: DRAW_TEXT_FORMAT,
) {
    if font == 0 {
        return;
    }
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut r = rect;
    unsafe {
        let _ = SelectObject(hdc, HFONT(font as *mut _).into());
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, color);
        let _ = DrawTextW(hdc, &mut wide, &mut r, format);
    }
}

/// 在给定矩形内填充实心色块（顶栏分区 / 斑马纹 / accent 竖条 / 分隔线）。
fn fill_bar(mem: HDC, rect: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        let _ = FillRect(mem, &rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// 双缓冲自绘整帧（按三态分支）。
fn paint(hwnd: HWND, hdc: HDC) {
    let mut rc = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut rc) };
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 {
        return;
    }

    unsafe {
        // 内存 DC 双缓冲，避免闪烁。
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old_bmp = SelectObject(mem, bmp.into());

        {
            let st = state();
            match st.mode {
                MODE_PILL => paint_pill(mem, &st, w, h),
                MODE_LIST => paint_list(mem, &st, w, h),
                _ => {}
            }
        }

        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        let _ = SelectObject(mem, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
    }
}

/// 绘制胶囊条（收起态）：实心 accent 底 + 圆角描边 + 白色完整标签。
fn paint_pill(mem: HDC, st: &State, w: i32, h: i32) {
    let t = if st.dark { &DARK } else { &LIGHT };
    let full = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    fill_bar(mem, full, t.accent);

    unsafe {
        let pen = CreatePen(PS_SOLID, 1, t.border);
        let old_pen = SelectObject(mem, pen.into());
        let old_brush = SelectObject(mem, GetStockObject(NULL_BRUSH));
        let _ = RoundRect(mem, 0, 0, w, h, h, h);
        let _ = SelectObject(mem, old_brush);
        let _ = SelectObject(mem, old_pen);
        let _ = DeleteObject(pen.into());
    }

    // 直接读 st.items.len()：paint 已持 STATE 锁，不可再调 pill_label() 重入。
    let label = format!("最近文件夹 · {} 条", st.items.len());
    let pad = ((PILL_PAD_X as f32 * st.scale).round() as i32).max(4);
    let text_rect = RECT {
        left: pad,
        top: 0,
        right: (w - pad).max(pad + 1),
        bottom: h,
    };
    draw_text(
        mem,
        &label,
        text_rect,
        rgb(0xFF, 0xFF, 0xFF),
        st.font_sub,
        DRAW_TEXT_FORMAT(
            DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0 | DT_NOPREFIX.0,
        ),
    );
}

/// 绘制列表（展开态）：顶栏 + 斑马纹条目 + 三级层次。
fn paint_list(mem: HDC, st: &State, w: i32, h: i32) {
    let t = if st.dark { &DARK } else { &LIGHT };
    let scale = st.scale;
    let pad_x = (PAD_X as f32 * scale) as i32;
    let header_h = (HEADER_H as f32 * scale) as i32;
    let item_h = (ITEM_H as f32 * scale) as i32;
    let num_w = (NUM_W as f32 * scale) as i32;
    let num_gap = (NUM_GAP as f32 * scale) as i32;
    let x0 = pad_x + num_w + num_gap;
    let font_main = st.font_main;
    let font_sub = st.font_sub;

    // 主标题 / 副标题的垂直偏移（相对行顶）。序号与主标题共用同一 top 与高度，保证基线对齐。
    let title_top = (4.0 * scale) as i32;
    let title_h = (17.0 * scale) as i32;
    let sub_top = (22.0 * scale) as i32;
    let fmt_title = DRAW_TEXT_FORMAT(
        DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0 | DT_NOPREFIX.0,
    );
    let fmt_num = DRAW_TEXT_FORMAT(DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let fmt_head = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let fmt_head_right =
        DRAW_TEXT_FORMAT(DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);

    // 整体背景。
    let full = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    fill_bar(mem, full, t.bg);

    // —— 顶栏分区：独立底色 + accent 标记 + 标题 + 条数 + 收起把手 ——
    let header_rect = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: header_h,
    };
    fill_bar(mem, header_rect, t.header_bg);

    let mark_w = (3.0 * scale).max(1.0) as i32;
    let mark_h = (12.0 * scale) as i32;
    let mark = RECT {
        left: pad_x,
        top: (header_h - mark_h) / 2,
        right: pad_x + mark_w,
        bottom: (header_h + mark_h) / 2,
    };
    fill_bar(mem, mark, t.accent);

    let title_rect = RECT {
        left: pad_x + (10.0 * scale) as i32,
        top: 0,
        right: w / 2,
        bottom: header_h,
    };
    let title = if st.toast.is_empty() {
        "最近文件夹".to_string()
    } else {
        st.toast.clone()
    };
    draw_text(mem, &title, title_rect, t.text, font_main, fmt_head);

    let handle_w = (HANDLE_W as f32 * scale) as i32;
    let exit_w = (EXIT_W as f32 * scale) as i32;
    let count_text = format!("{} 项", st.items.len());
    let count_rect = RECT {
        left: w / 2,
        top: 0,
        right: w - pad_x - handle_w - exit_w - pad_x * 2,
        bottom: header_h,
    };
    draw_text(
        mem,
        &count_text,
        count_rect,
        t.faint,
        font_sub,
        fmt_head_right,
    );

    // 收起把手：顶栏右侧一条 accent 小横条（点击收起成胶囊）。
    let handle_h = (HANDLE_H as f32 * scale).max(2.0) as i32;
    let handle = RECT {
        left: w - pad_x - exit_w - pad_x - handle_w,
        top: (header_h - handle_h) / 2,
        right: w - pad_x - exit_w - pad_x,
        bottom: (header_h + handle_h) / 2,
    };
    fill_bar(mem, handle, t.accent);

    // 退出按钮「×」：托盘回调失效时也能可靠退出，不依赖通知区。
    let exit_rect = RECT {
        left: w - pad_x - exit_w,
        top: 0,
        right: w - pad_x,
        bottom: header_h,
    };
    draw_text(mem, "×", exit_rect, t.faint, font_main, fmt_head_right);

    // 顶栏分隔线（accent）。
    let sep = RECT {
        left: pad_x,
        top: header_h - 1,
        right: w - pad_x,
        bottom: header_h,
    };
    fill_bar(mem, sep, t.accent);

    if st.items.is_empty() {
        // 空状态提示（弱灰，与条目左对齐）。
        let hr = RECT {
            left: pad_x,
            top: header_h,
            right: w - pad_x,
            bottom: h,
        };
        draw_text(mem, "暂无最近文件夹", hr, t.faint, font_sub, fmt_num);
    } else {
        let n = st.items.len();
        for i in 0..n {
            let top = header_h + i as i32 * item_h;
            let is_hover = st.hover == i as isize;

            // 斑马纹：奇数行用交替底色，hover 行用 accent 淡色高亮（优先级最高）。
            let row_color = if is_hover {
                t.hover
            } else if i % 2 == 1 {
                t.row_alt
            } else {
                t.bg
            };
            let row_rect = RECT {
                left: 0,
                top,
                right: w,
                bottom: top + item_h,
            };
            fill_bar(mem, row_rect, row_color);

            // 分组分隔线：全局时间线与当前程序历史交界处画一条 1px 细线，不额外占行高。
            let group = st.groups.get(i).copied().unwrap_or(0);
            if i > 0 && st.groups.get(i) != st.groups.get(i - 1) {
                let sep = RECT {
                    left: 0,
                    top,
                    right: w,
                    bottom: top + 1,
                };
                fill_bar(mem, sep, t.accent);
            }

            // 左侧竖条：全局组第 1 条 / hover 用 accent；程序历史组用淡灰，视觉上自然分组。
            if is_hover || i == 0 || group == GROUP_PROGRAM {
                let bw = (2.0 * scale).max(1.0) as i32;
                let bar_h = (item_h - (8.0 * scale) as i32).max(1);
                let bar = RECT {
                    left: 0,
                    top: top + (item_h - bar_h) / 2,
                    right: bw,
                    bottom: top + (item_h + bar_h) / 2,
                };
                fill_bar(
                    mem,
                    bar,
                    if is_hover || group != GROUP_PROGRAM {
                        t.accent
                    } else {
                        t.faint
                    },
                );
            }

            let path = &st.items[i];
            let (name, parent) = split_path(path);

            // 序号与主标题同一 top/高度（基线对齐），右对齐到序号列。
            let num = format!("{}", i + 1);
            let num_rect = RECT {
                left: pad_x,
                top: top + title_top,
                right: pad_x + num_w,
                bottom: top + title_top + title_h,
            };
            draw_text(mem, &num, num_rect, t.accent, font_main, fmt_num);

            // 文件夹名（主标题，主色 Medium）。
            let name_rect = RECT {
                left: x0,
                top: top + title_top,
                right: w - pad_x,
                bottom: top + title_top + title_h,
            };
            draw_text_middle(mem, &name, name_rect, t.text, font_main, fmt_title);

            // 父路径（副标题，次级灰 Regular），按实测像素宽做中间省略，保住尾部目录名。
            if !parent.is_empty() {
                let parent_rect = RECT {
                    left: x0,
                    top: top + sub_top,
                    right: w - pad_x,
                    bottom: top + item_h,
                };
                draw_text_middle(
                    mem,
                    &parent,
                    parent_rect,
                    t.sub,
                    font_sub,
                    DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_TOP.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0),
                );
            }
        }
    }

    // 1px 描边（圆角，配合 CS_DROPSHADOW 形成边界）。
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, t.border);
        let old_pen = SelectObject(mem, pen.into());
        let null_brush = GetStockObject(NULL_BRUSH);
        let old_brush = SelectObject(mem, null_brush);
        let r = (RADIUS as f32 * scale * 2.0) as i32;
        let _ = RoundRect(mem, 0, 0, w - 1, h - 1, r, r);
        let _ = SelectObject(mem, old_pen);
        let _ = SelectObject(mem, old_brush);
        let _ = DeleteObject(pen.into());
    }
}

/// 注册鼠标移出追踪（用于清除 hover）。
fn track_mouse(hwnd: HWND) {
    let mut tme = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
}

/// 从 lParam 提取客户区坐标（低 16 位 x，高 16 位 y）。
fn mouse_pos(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

/// 依据 y 坐标计算所在行（-1 = 不在任何行；顶栏区域也算 -1）。
fn row_at_y(y: i32, scale: f32, total: usize) -> isize {
    let header_h = (HEADER_H as f32 * scale) as i32;
    let item_h = (ITEM_H as f32 * scale) as i32;
    if y < header_h {
        return -1;
    }
    let row = ((y - header_h) / item_h) as isize;
    if row < 0 || (row as usize) >= total {
        -1
    } else {
        row
    }
}

/// 判断坐标是否落在「收起把手」区域（顶栏右侧彩色小横条）。
fn hit_collapse_handle(x: i32, y: i32, w: i32, scale: f32) -> bool {
    let header_h = (HEADER_H as f32 * scale) as i32;
    let pad_x = (PAD_X as f32 * scale) as i32;
    let handle_w = (HANDLE_W as f32 * scale) as i32;
    let exit_w = (EXIT_W as f32 * scale) as i32;
    if y < 0 || y >= header_h {
        return false;
    }
    // 放宽点击热区（比视觉把手略大，方便点中），为「×」退出按钮让位。
    let right = w - pad_x - exit_w - pad_x;
    let left = right - handle_w - pad_x;
    x >= left && x <= right
}

fn hit_exit_button(x: i32, y: i32, w: i32, scale: f32) -> bool {
    let header_h = (HEADER_H as f32 * scale) as i32;
    let pad_x = (PAD_X as f32 * scale) as i32;
    let exit_w = (EXIT_W as f32 * scale) as i32;
    if y < 0 || y >= header_h {
        return false;
    }
    x >= w - pad_x - exit_w - 6
}

unsafe extern "system" fn pane_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // 不抢焦点：点击浮窗不激活它，对话框保持焦点。
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            paint(hwnd, hdc);
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mode = state().mode;
            if mode == MODE_LIST {
                let (_, y) = mouse_pos(lparam);
                track_mouse(hwnd);
                let new_hover = {
                    let st = state();
                    row_at_y(y, st.scale, st.items.len())
                };
                let mut st = state();
                if new_hover != st.hover {
                    st.hover = new_hover;
                    drop(st);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let mut st = state();
            if st.hover != -1 {
                st.hover = -1;
                drop(st);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mode = state().mode;
            match mode {
                // 胶囊态：点击 → 展开列表。
                MODE_PILL => {
                    expand_from_pill(hwnd);
                }
                // 列表态：先判断收起把手，再判断条目行。
                MODE_LIST => {
                    let (x, y) = mouse_pos(lparam);
                    let (scale, w) = {
                        let st = state();
                        (st.scale, (PANE_W as f32 * st.scale) as i32)
                    };
                    if hit_exit_button(x, y, w, scale) {
                        let owner = *OWNER_HWND.lock().unwrap();
                        if owner != 0 {
                            unsafe {
                                let _ = PostMessageW(
                                    Some(HWND(owner as *mut _)),
                                    WM_APP_EXIT,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        }
                    } else if hit_collapse_handle(x, y, w, scale) {
                        collapse(hwnd);
                    } else {
                        let (row, owner) = {
                            let st = state();
                            (
                                row_at_y(y, st.scale, st.items.len()),
                                *OWNER_HWND.lock().unwrap(),
                            )
                        };
                        if row >= 0 && owner != 0 {
                            unsafe {
                                let _ = PostMessageW(
                                    Some(HWND(owner as *mut _)),
                                    WM_APP_ITEM_CLICKED,
                                    WPARAM(row as usize),
                                    LPARAM(0),
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                // 无操作超时：列表态且鼠标已移出 → 自动收起成胶囊。
                TIMER_COLLAPSE => {
                    let (mode, hover) = {
                        let st = state();
                        (st.mode, st.hover)
                    };
                    if mode == MODE_LIST {
                        if hover == -1 {
                            collapse(hwnd);
                        } else {
                            // 用户仍在列表上，按当前配置续期再等。
                            start_collapse_timer(hwnd);
                        }
                    }
                }
                // 顶栏临时提示到期：清空并恢复标题。
                TIMER_TOAST => {
                    kill_timer(hwnd, TIMER_TOAST);
                    {
                        let mut st = state();
                        st.toast.clear();
                    }
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                // 无锚点胶囊闲置隐藏到期。
                TIMER_PILL_IDLE => on_pill_idle(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
