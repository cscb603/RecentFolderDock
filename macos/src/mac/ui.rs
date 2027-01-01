//! 主线程 UI 状态（thread_local 单例）+ 布局尺寸常量。
//! 所有字段只在主线程读写（AppKit 回调都在主线程）。

use super::dialog::DialogInfo;
use crate::rank::RankedItem;
use std::cell::RefCell;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Hidden,
    List,
    Capsule,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Warn,
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub text: String,
    pub until: Instant,
    pub kind: ToastKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn min_x(&self) -> f64 {
        self.x
    }
    pub fn max_x(&self) -> f64 {
        self.x + self.w
    }
    pub fn min_y(&self) -> f64 {
        self.y
    }
    pub fn max_y(&self) -> f64 {
        self.y + self.h
    }
    pub fn center_x(&self) -> f64 {
        self.x + self.w / 2.0
    }
}

// 布局常量（pt）
pub const HEADER_H: f64 = 28.0;
pub const SEC_H: f64 = 18.0;
pub const ROW_H: f64 = 38.0;
pub const PAD_B: f64 = 4.0;
pub const TOAST_H: f64 = 26.0;
pub const BANNER_H: f64 = 26.0;
pub const MAX_VISIBLE_ROWS: usize = 8;
pub const CAPSULE_W: f64 = 88.0;
pub const CAPSULE_H: f64 = 24.0;
pub const PANEL_RADIUS: f64 = 10.0;

pub struct UiState {
    pub mode: Mode,
    pub items: Vec<RankedItem>,
    pub total_pool: usize,
    pub offline: usize,
    pub hover: Option<usize>,
    pub selected: Option<usize>,
    /// 滚动像素偏移（列表视口）
    pub scroll: f64,
    pub toast: Option<Toast>,
    /// 当前锚定的对话框
    pub dialog: Option<DialogInfo>,
    /// 最近一次确认对话框存在的时间（宽限 1.5s 用）
    pub dialog_seen: Option<Instant>,
    /// 当前面板是否处于锚定（对话框旁）模式
    pub anchored: bool,
    /// 浮窗模式锚点（托盘图标矩形，Cocoa 屏幕坐标）
    pub float_anchor: Option<Rect>,
    /// 是否接受键盘导航（只有主动呼出的浮窗为 true）
    pub keyboard: bool,
    pub last_interaction: Instant,
    pub capsule_since: Option<Instant>,
    pub ax_trusted: bool,
    /// 当前 App 上下文（bundle id，用于排序加权）
    pub app_ctx: Option<String>,
    pub panel_w: f64,
    /// 贴窗时按可用空间动态压缩的可见行数（避免遮挡对话框内容）
    pub max_rows: usize,
    pub collapse_ms: u64,
    pub capsule_hide_ms: u64,
    /// 右键菜单作用的行
    pub ctx_menu_path: Option<String>,
    /// 列表刷新中（避免闪烁用，占位）
    pub loading: bool,
    /// 已发起的跳转（防连点）
    pub jumping: bool,
    /// 跳转后需要持久化的 state（等主循环落盘）
    pub state_dirty: bool,
    pub jump_ok_count: u64,
    pub jump_fail_count: u64,
    /// 当前是否深色外观（由 apply_theme 按配置/系统外观写入，绘制配色用）
    pub dark: bool,
    /// 鼠标悬停在胶囊上
    pub capsule_hover: bool,
}

impl UiState {
    #[allow(clippy::new_without_default)]
    pub fn new() -> UiState {
        UiState {
            mode: Mode::Hidden,
            items: Vec::new(),
            total_pool: 0,
            offline: 0,
            hover: None,
            selected: None,
            scroll: 0.0,
            toast: None,
            dialog: None,
            dialog_seen: None,
            anchored: false,
            float_anchor: None,
            keyboard: false,
            last_interaction: Instant::now(),
            capsule_since: None,
            ax_trusted: false,
            app_ctx: None,
            panel_w: 340.0,
            max_rows: MAX_VISIBLE_ROWS,
            collapse_ms: 4000,
            capsule_hide_ms: 30000,
            ctx_menu_path: None,
            loading: false,
            jumping: false,
            state_dirty: false,
            jump_ok_count: 0,
            jump_fail_count: 0,
            dark: false,
            capsule_hover: false,
        }
    }

    pub fn touch(&mut self) {
        self.last_interaction = Instant::now();
    }

    pub fn effective_collapse_ms(&self) -> u64 {
        self.collapse_ms
    }

    pub fn toast_active(&self, now: Instant) -> bool {
        self.toast.as_ref().map(|t| now < t.until).unwrap_or(false)
    }

    pub fn banner_active(&self) -> bool {
        !self.ax_trusted
    }
}

thread_local! {
    static UI: RefCell<UiState> = RefCell::new(UiState::new());
}

pub fn with<R>(f: impl FnOnce(&mut UiState) -> R) -> R {
    UI.with(|cell| {
        let mut g = cell.borrow_mut();
        f(&mut g)
    })
}

/// 只读访问（draw 里用；内部仍是 RefCell，但调用方不要嵌套 with）。
pub fn with_ref<R>(f: impl FnOnce(&UiState) -> R) -> R {
    UI.with(|cell| {
        let g = cell.borrow();
        f(&g)
    })
}

// ---------------------------------------------------------------------------
// 布局计算（纯逻辑，可单测）
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct RowBox {
    pub index: usize,
    pub y: f64,
    pub h: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SecBox {
    pub label: &'static str,
    pub y: f64,
    pub h: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub content_h: f64,
    pub rows: Vec<RowBox>,
    pub sections: Vec<SecBox>,
}

/// 列表内容布局（不含 header / toast）：按段头 + 行依次排。
pub fn compute_layout(items: &[RankedItem]) -> Layout {
    let mut y = 0.0;
    let mut rows = Vec::new();
    let mut sections = Vec::new();
    let mut last_section: Option<crate::rank::Section> = None;
    for (i, it) in items.iter().enumerate() {
        if last_section != Some(it.section) {
            sections.push(SecBox {
                label: it.section.label_cn(),
                y,
                h: SEC_H,
            });
            y += SEC_H;
            last_section = Some(it.section);
        }
        rows.push(RowBox {
            index: i,
            y,
            h: ROW_H,
        });
        y += ROW_H;
    }
    Layout {
        content_h: y,
        rows,
        sections,
    }
}

/// 列表视口最大高度（header + 段头 + 最多 MAX_VISIBLE_ROWS 行 + 底部留白）。
pub fn max_viewport_h() -> f64 {
    HEADER_H + SEC_H * 2.0 + ROW_H * MAX_VISIBLE_ROWS as f64 + PAD_B
}

// ---------------------------------------------------------------------------
// 视图布局（绘制 + 命中测试共用）
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ViewLayout {
    pub layout: Layout,
    pub w: f64,
    pub h: f64,
    pub banner: bool,
    pub toast: bool,
    /// 列表内容区域起始 y（header + 可选权限条之后）
    pub content_top: f64,
    /// 列表内容视口高度
    pub content_view_h: f64,
    pub max_scroll: f64,
}

impl UiState {
    pub fn mode_is_list(&self) -> bool {
        self.mode == Mode::List
    }

    pub fn view_layout(&self, now: Instant) -> ViewLayout {
        match self.mode {
            Mode::Hidden => ViewLayout {
                layout: Layout::default(),
                w: 0.0,
                h: 0.0,
                banner: false,
                toast: false,
                content_top: HEADER_H,
                content_view_h: 0.0,
                max_scroll: 0.0,
            },
            Mode::Capsule => ViewLayout {
                layout: Layout::default(),
                w: CAPSULE_W,
                h: CAPSULE_H,
                banner: false,
                toast: false,
                content_top: 0.0,
                content_view_h: 0.0,
                max_scroll: 0.0,
            },
            Mode::List => {
                let layout = compute_layout(&self.items);
                let banner = self.banner_active();
                let toast = self.toast_active(now);
                let max_list_h = HEADER_H
                    + BANNER_H
                    + SEC_H * 2.0
                    + ROW_H * self.max_rows.max(1) as f64
                    + PAD_B
                    + TOAST_H;
                let mut content_view_h = layout.content_h;
                let mut h = HEADER_H
                    + if banner { BANNER_H } else { 0.0 }
                    + content_view_h
                    + PAD_B
                    + if toast { TOAST_H } else { 0.0 };
                if h > max_list_h {
                    // 压缩内容视口
                    let overflow = h - max_list_h;
                    content_view_h = (content_view_h - overflow).max(ROW_H);
                    h = HEADER_H
                        + if banner { BANNER_H } else { 0.0 }
                        + content_view_h
                        + PAD_B
                        + if toast { TOAST_H } else { 0.0 };
                }
                let max_scroll = (layout.content_h - content_view_h).max(0.0);
                ViewLayout {
                    layout,
                    w: self.panel_w,
                    h,
                    banner,
                    toast,
                    content_top: HEADER_H + if banner { BANNER_H } else { 0.0 },
                    content_view_h,
                    max_scroll,
                }
            }
        }
    }
}

/// 命中测试结果
#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    None,
    Row(usize),
    Banner,
    Toast,
    Capsule,
}

/// 在视图坐标系（左上原点）里做命中测试。
pub fn hit_test(ui: &UiState, l: &ViewLayout, _x: f64, y: f64) -> Hit {
    if ui.mode == Mode::Capsule {
        return Hit::Capsule;
    }
    if ui.mode != Mode::List {
        return Hit::None;
    }
    if l.banner && (HEADER_H..HEADER_H + BANNER_H).contains(&y) {
        return Hit::Banner;
    }
    if l.toast && y >= l.h - TOAST_H {
        return Hit::Toast;
    }
    if !(l.content_top..=l.content_top + l.content_view_h).contains(&y) {
        return Hit::None;
    }
    let cy = y - l.content_top + ui.scroll;
    for r in &l.layout.rows {
        if cy >= r.y && cy < r.y + r.h {
            return Hit::Row(r.index);
        }
    }
    Hit::None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rank::{RankedItem, Section};
    use crate::sources::SourceKind;

    fn it(path: &str, section: Section) -> RankedItem {
        RankedItem {
            path: path.into(),
            name: path.into(),
            score: 1.0,
            source: SourceKind::Own,
            pinned: false,
            ts: 0,
            section,
        }
    }

    #[test]
    fn layout_has_two_sections() {
        let items = vec![
            it("/a", Section::Timeline),
            it("/b", Section::Timeline),
            it("/c", Section::Frequent),
            it("/d", Section::Frequent),
        ];
        let l = compute_layout(&items);
        assert_eq!(l.sections.len(), 2);
        assert_eq!(l.sections[0].label, "最近打开");
        assert_eq!(l.sections[1].label, "常用");
        assert_eq!(l.rows.len(), 4);
        // 28 + 38 + 38 + 18 + 38 + 38 = 198
        assert_eq!(l.content_h, SEC_H * 2.0 + ROW_H * 4.0);
        assert_eq!(l.rows[0].y, SEC_H);
        assert_eq!(l.rows[2].y, SEC_H + ROW_H * 2.0 + SEC_H);
    }

    #[test]
    fn layout_single_section() {
        let items = vec![it("/a", Section::Timeline), it("/b", Section::Timeline)];
        let l = compute_layout(&items);
        assert_eq!(l.sections.len(), 1);
        assert_eq!(l.content_h, SEC_H + ROW_H * 2.0);
    }
}
