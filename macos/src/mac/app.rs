//! GUI 主控制器：NSApplication(Accessory) + 状态栏图标 + 热键轮询 +
//! 0.1s 定时器驱动的三态状态机（Hidden / List / Capsule）。
//!
//! 线程铁律：
//! - AppKit / 面板 / 配置状态 只在主线程（本文件所有函数都在主线程被调用）。
//! - AX ⇧⌘G 跳转在独立 worker 线程执行，结果经 channel 回主线程。

use super::dialog::{self, DialogInfo};
use super::ui::{self, Mode, Rect, Toast, ToastKind};
use super::{ax, launch, panel};
use crate::config::Config;
use crate::rank::RankedItem;
use crate::single_instance::InstanceLock;
use crate::sources;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSControlStateValueOff, NSControlStateValueOn,
    NSEventMask, NSEventModifierFlags, NSEventType, NSImage, NSMenu, NSMenuItem, NSStatusBar,
    NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString, NSTimer};
use std::cell::{Cell, RefCell};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

const BEAT_HIDDEN_MS: u64 = 500;
const BEAT_VISIBLE_MS: u64 = 200;
const DIALOG_GRACE_MS: u64 = 1500;
const TOAST_MS: u64 = 2500;
const TICK_SECS: f64 = 0.1;

#[inline]
fn any<T: objc2::Message + ?Sized>(obj: &T) -> &AnyObject {
    unsafe { &*(obj as *const T as *const AnyObject) }
}

fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().expect("必须在主线程")
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// 线程局部状态（全部只在主线程访问）
// ---------------------------------------------------------------------------

struct Job {
    path: String,
    host_pid: i32,
    service_pid: i32,
    app: String,
}

struct Done {
    path: String,
    app: String,
    ok: bool,
    method: String,
    detail: String,
    dur_ms: u64,
}

thread_local! {
    static CFG: RefCell<Config> = RefCell::new(Config::default());
    static ST: RefCell<crate::state::State> = RefCell::new(crate::state::State::default());
    static PLACED: Cell<Rect> = const { Cell::new(Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 }) };
    static JOB_TX: RefCell<Option<Sender<Job>>> = const { RefCell::new(None) };
    static DONE_RX: RefCell<Option<Receiver<Done>>> = const { RefCell::new(None) };
    static STATUS: RefCell<Option<Retained<NSStatusItem>>> = const { RefCell::new(None) };
    static MENU: RefCell<Option<Retained<NSMenu>>> = const { RefCell::new(None) };
    static MENU_ITEMS: RefCell<Vec<Retained<NSMenuItem>>> = const { RefCell::new(Vec::new()) };
    static DELEGATE: RefCell<Option<Retained<RFDelegate>>> = const { RefCell::new(None) };
    static TIMER: RefCell<Option<Retained<NSTimer>>> = const { RefCell::new(None) };
    static HOTKEY: RefCell<Option<super::hotkey::HotkeyHandle>> = const { RefCell::new(None) };
    static HK_ID: Cell<u32> = const { Cell::new(0) };
    static LAST_BEAT: Cell<Option<Instant>> = const { Cell::new(None) };
    static PROMPTED: Cell<bool> = const { Cell::new(false) };
    static PENDING_TOAST: RefCell<Option<(String, ToastKind)>> = const { RefCell::new(None) };
    static REDRAW: Cell<bool> = const { Cell::new(false) };
    static DEMO_SHOWN: Cell<bool> = const { Cell::new(false) };
    static FIRST_SHOWN: Cell<bool> = const { Cell::new(false) };
    static STARTED_AT: Cell<Option<Instant>> = const { Cell::new(None) };
    static TICK_COUNT: Cell<u64> = const { Cell::new(0) };
    static LAST_WAKE: RefCell<String> = const { RefCell::new(String::new()) };
    static PROBE_LOGGED: Cell<bool> = const { Cell::new(false) };
}

/// 演示/自动化钩子（仅环境变量开启）：
/// - `RFD_DEMO_SHOW=1`：启动约 0.3s 后自动呼出浮窗列表（便于截图/AI 演示）
/// - `RFD_DEMO_QUIT_MS=<ms>`：运行到该毫秒数自动退出（仅演示/测试）
fn demo_hooks(mtm: MainThreadMarker) {
    let started = STARTED_AT.with(|t| t.get());
    let Some(t0) = started else { return };
    let elapsed = t0.elapsed().as_millis() as u64;
    if !DEMO_SHOWN.with(|d| d.get()) && elapsed >= 300 {
        DEMO_SHOWN.with(|d| d.set(true));
        if std::env::var("RFD_DEMO_SHOW")
            .map(|v| v == "1")
            .unwrap_or(false)
        {
            toggle_floating(mtm, status_anchor());
        }
    }
    if let Ok(ms) = std::env::var("RFD_DEMO_QUIT_MS") {
        if let Ok(ms) = ms.parse::<u64>() {
            if ms > 0 && elapsed >= ms {
                crate::log::info("app", "RFD_DEMO_QUIT_MS 到时，自动退出");
                NSApplication::sharedApplication(mtm).terminate(None);
            }
        }
    }
}

fn request_redraw() {
    REDRAW.with(|r| r.set(true));
}

fn flush_redraw() {
    if REDRAW.with(|r| r.replace(false)) {
        panel::redraw();
    }
}

fn cfg_load() -> Config {
    let c = Config::load();
    CFG.with(|x| *x.borrow_mut() = c.clone());
    c
}

fn cfg_get() -> Config {
    CFG.with(|x| x.borrow().clone())
}

fn state_record(path: &str, app: &str, ok: bool, method: &str, dur_ms: u64) {
    let ts = now_secs();
    let snapshot = ST.with(|s| {
        let mut st = s.borrow_mut();
        st.record_jump(path, app, ok, method, dur_ms, ts);
        st.clone()
    });
    if let Err(e) = snapshot.save() {
        crate::log::warn("state", &format!("写 state 失败：{e}"));
    }
}

fn set_toast(text: &str, kind: ToastKind) {
    let until = Instant::now() + Duration::from_millis(TOAST_MS);
    ui::with(|ui| {
        ui.toast = Some(Toast {
            text: text.to_string(),
            until,
            kind,
        });
    });
    apply_frame(mtm());
    request_redraw();
}

// ---------------------------------------------------------------------------
// 刷新与定位
// ---------------------------------------------------------------------------

fn refresh_items(app: Option<&str>) {
    let cfg = cfg_get();
    let now = now_secs();
    let (rep, r) = ST.with(|s| {
        let st = s.borrow();
        let rep = sources::collect(&cfg, &st, now);
        let r = crate::rank::rank(rep.items.clone(), &cfg, &st, app, now);
        (rep, r)
    });
    ui::with(|ui| {
        ui.items = r.items;
        ui.total_pool = r.total_pool;
        ui.offline = rep.offline;
        let l = ui.view_layout(Instant::now());
        if ui.scroll > l.max_scroll {
            ui.scroll = l.max_scroll;
        }
        if ui.items.is_empty() {
            ui.selected = None;
            ui.hover = None;
        } else if let Some(sel) = ui.selected {
            if sel >= ui.items.len() {
                ui.selected = Some(ui.items.len() - 1);
            }
        }
    });
}
/// 按当前 UI 状态算目标矩形并落位（锚定对话框 / 状态栏图标 / 屏幕顶部居中）。
fn apply_frame(mtm: MainThreadMarker) {
    let now = Instant::now();
    let (mode, w, h) = ui::with_ref(|ui| {
        let l = ui.view_layout(now);
        (ui.mode, l.w, l.h)
    });
    if mode == Mode::Hidden || w <= 0.0 || h <= 0.0 {
        return;
    }
    let primary_h = panel::primary_screen_height(mtm);
    let rect = ui::with_ref(|ui| {
        let dialog_rect = ui
            .dialog
            .as_ref()
            .map(|d| panel::dialog_rect_cocoa(d, primary_h));
        let anchor = dialog_rect.or(ui.float_anchor);
        match anchor {
            Some(a) => {
                let vis = panel::screen_visible_for_rect(mtm, a);
                if mode == Mode::Capsule {
                    if ui.anchored {
                        panel::place_capsule(a, vis, 8.0)
                    } else {
                        panel::place_near(a, w, h, vis, 6.0)
                    }
                } else {
                    panel::place_near(a, w, h, vis, 8.0)
                }
            }
            None => {
                let vis = panel::visible_frame_with_mouse(mtm);
                panel::place_floating_top(vis, w, h)
            }
        }
    });
    let prev = PLACED.with(|p| p.get());
    let changed = (prev.x - rect.x).abs() > 0.01
        || (prev.y - rect.y).abs() > 0.01
        || (prev.w - rect.w).abs() > 0.01
        || (prev.h - rect.h).abs() > 0.01;
    if changed {
        PLACED.with(|p| p.set(rect));
        panel::set_frame(rect);
        crate::log::debug_extra(
            "ui",
            "面板落位",
            serde_json::json!({"x": rect.x, "y": rect.y, "w": rect.w, "h": rect.h, "mode": format!("{mode:?}")}),
        );
    }
}

fn status_anchor() -> Option<Rect> {
    STATUS.with(|s| {
        let b = s.borrow();
        let item = b.as_ref()?;
        let btn = item.button(mtm())?;
        let win = btn.window()?;
        let f = win.frame();
        Some(Rect::new(
            f.origin.x,
            f.origin.y,
            f.size.width,
            f.size.height,
        ))
    })
}

// ---------------------------------------------------------------------------
// 显示 / 隐藏
// ---------------------------------------------------------------------------

fn app_off(cfg: &Config, d: &DialogInfo) -> bool {
    cfg.auto_popup_apps_off.iter().any(|x| {
        let x = x.trim();
        !x.is_empty() && (x == d.host_bundle || x == d.host_name)
    })
}

/// 按配置设置面板明暗外观：auto 跟随系统有效外观。
fn apply_theme(cfg: &Config) {
    let dark = match cfg.theme.as_str() {
        "dark" => true,
        "light" => false,
        _ => {
            let app = NSApplication::sharedApplication(mtm());
            let name = app.effectiveAppearance().name().to_string();
            name.contains("Dark")
        }
    };
    panel::set_appearance(dark);
    ui::with(|ui| ui.dark = dark);
}

/// 贴窗时按四周可用空间压缩可见行数，尽量不遮挡文件对话框的内容区。
fn anchored_rows(mtm: MainThreadMarker, d: &DialogInfo, panel_w: f64) -> usize {
    let vis = panel::visible_frame_with_mouse(mtm);
    let r = panel::dialog_rect_cocoa(d, panel::primary_screen_height(mtm));
    // 左右任一侧能完整放下：保持完整行数
    if r.max_x() + 8.0 + panel_w <= vis.max_x() - 8.0
        || r.min_x() - 8.0 - panel_w >= vis.min_x() + 8.0
    {
        return ui::MAX_VISIBLE_ROWS;
    }
    let below = r.min_y() - 8.0 - vis.min_y();
    let above = vis.max_y() - r.max_y() - 8.0;
    let avail = below.max(above);
    let fixed = ui::HEADER_H + ui::BANNER_H + ui::SEC_H * 2.0 + ui::PAD_B + ui::TOAST_H + 8.0;
    let rows = ((avail - fixed) / ui::ROW_H).floor() as usize;
    rows.clamp(3, ui::MAX_VISIBLE_ROWS)
}

fn show_list(
    mtm: MainThreadMarker,
    dialog: Option<DialogInfo>,
    float_anchor: Option<Rect>,
    app_ctx: Option<String>,
    keyboard: bool,
) {
    let cfg = cfg_load();
    if !cfg.enabled {
        crate::log::info("ui", "config.enabled=false，忽略显示请求");
        return;
    }
    let anchored = dialog.is_some();
    let max_rows = dialog
        .as_ref()
        .map(|d| anchored_rows(mtm, d, cfg.panel_width))
        .unwrap_or(ui::MAX_VISIBLE_ROWS);
    apply_theme(&cfg);
    ui::with(|ui| {
        ui.mode = Mode::List;
        ui.anchored = anchored;
        ui.keyboard = keyboard;
        ui.dialog = dialog;
        ui.dialog_seen = Some(Instant::now());
        ui.float_anchor = float_anchor;
        ui.app_ctx = app_ctx;
        ui.hover = None;
        ui.selected = None;
        ui.scroll = 0.0;
        ui.jumping = false;
        ui.capsule_since = None;
        ui.panel_w = cfg.panel_width;
        ui.max_rows = max_rows;
        ui.collapse_ms = cfg.collapse_after_ms;
        ui.capsule_hide_ms = cfg.capsule_hide_after_ms;
        ui.toast = None;
        ui.ax_trusted = ax::is_process_trusted();
        ui.last_interaction = Instant::now();
    });
    let app = ui::with_ref(|ui| ui.app_ctx.clone());
    refresh_items(app.as_deref());
    ui::with(|ui| {
        if ui.items.is_empty() {
            ui.selected = None;
        } else if ui.keyboard {
            ui.selected = Some(0);
        }
    });
    let pending = PENDING_TOAST.with(|p| p.borrow_mut().take());
    if let Some((t, k)) = pending {
        set_toast(&t, k);
    }
    panel::set_can_key(keyboard, keyboard, mtm);
    apply_frame(mtm);
    panel::order_front();
    request_redraw();
}

fn show_anchored(mtm: MainThreadMarker, d: DialogInfo) {
    crate::log::info_extra(
        "dialog",
        "发现系统文件对话框",
        serde_json::json!({
            "host": d.host_name,
            "bundle": d.host_bundle,
            "pid": d.host_pid,
            "service_pid": d.service_pid,
            "bounds": [d.bounds.x, d.bounds.y, d.bounds.w, d.bounds.h],
        }),
    );
    let app = if d.host_bundle.is_empty() {
        None
    } else {
        Some(d.host_bundle.clone())
    };
    show_list(mtm, Some(d), None, app, false);
}

fn hide_all(mtm: MainThreadMarker) {
    let was_keyboard = ui::with(|ui| {
        let k = ui.keyboard;
        ui.mode = Mode::Hidden;
        ui.anchored = false;
        ui.keyboard = false;
        ui.dialog = None;
        ui.dialog_seen = None;
        ui.float_anchor = None;
        ui.hover = None;
        ui.selected = None;
        ui.scroll = 0.0;
        ui.capsule_since = None;
        ui.jumping = false;
        ui.toast = None;
        ui.ctx_menu_path = None;
        k
    });
    PLACED.with(|p| {
        p.set(Rect {
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
        })
    });
    panel::order_out();
    if was_keyboard {
        let app = NSApplication::sharedApplication(mtm);
        app.deactivate();
    }
}

/// 热键 / 状态栏左键 / 菜单「呼出浮窗」：切换浮窗列表。
fn toggle_floating(mtm: MainThreadMarker, anchor: Option<Rect>) {
    let visible_floating = ui::with_ref(|ui| ui.mode != Mode::Hidden && !ui.anchored);
    if visible_floating {
        hide_all(mtm);
        return;
    }
    let fg = dialog::frontmost_app();
    let self_pid = std::process::id() as i32;
    let app_ctx = fg
        .filter(|f| f.pid != self_pid)
        .map(|f| f.bundle)
        .filter(|b| !b.is_empty());
    show_list(mtm, None, anchor, app_ctx, true);
    crate::log::info("ui", "浮窗列表已呼出");
}

fn enter_capsule(mtm: MainThreadMarker) {
    let changed = ui::with(|ui| {
        if ui.mode != Mode::List {
            return false;
        }
        ui.mode = Mode::Capsule;
        ui.capsule_since = Some(Instant::now());
        ui.hover = None;
        ui.selected = None;
        ui.keyboard = false;
        ui.toast = None;
        true
    });
    if !changed {
        return;
    }
    panel::set_can_key(false, false, mtm);
    apply_frame(mtm);
    request_redraw();
    crate::log::debug("ui", "列表超时收成胶囊");
}

pub fn expand_from_capsule() {
    let mtm = mtm();
    let Some(anchored) = ui::with(|ui| {
        if ui.mode != Mode::Capsule {
            return None;
        }
        ui.mode = Mode::List;
        ui.capsule_since = None;
        ui.last_interaction = Instant::now();
        ui.keyboard = !ui.anchored;
        Some(ui.anchored)
    }) else {
        return;
    };
    let cfg = cfg_load();
    ui::with(|ui| {
        ui.panel_w = cfg.panel_width;
        ui.collapse_ms = cfg.collapse_after_ms;
        ui.capsule_hide_ms = cfg.capsule_hide_after_ms;
    });
    let app = ui::with_ref(|ui| ui.app_ctx.clone());
    refresh_items(app.as_deref());
    ui::with(|ui| {
        ui.selected = if !anchored && !ui.items.is_empty() {
            Some(0)
        } else {
            None
        };
    });
    panel::set_can_key(!anchored, !anchored, mtm);
    apply_frame(mtm);
    panel::order_front();
    request_redraw();
    crate::log::debug("ui", "点击胶囊展开列表");
}

pub fn dismiss_toast() {
    ui::with(|ui| ui.toast = None);
    apply_frame(mtm());
    request_redraw();
}

pub fn open_ax_settings() {
    ax::open_accessibility_settings();
    crate::log::info("ax", "打开隐私与安全性设置（系统与 App 保护覆盖）");
}

// ---------------------------------------------------------------------------
// 点击与键盘
// ---------------------------------------------------------------------------

fn send_jump(job: Job) {
    let r = JOB_TX.with(|tx| match tx.borrow().as_ref() {
        Some(t) => t.send(job).map_err(|e| e.to_string()),
        None => Err("worker 未启动".to_string()),
    });
    if let Err(e) = r {
        crate::log::warn("jump", &format!("提交跳转任务失败：{e}"));
        ui::with(|ui| ui.jumping = false);
    }
}

pub fn on_click_row(index: usize, alt: bool) {
    let mtm = mtm();
    let Some(item) = ui::with_ref(|ui| {
        if ui.mode == Mode::List {
            ui.items.get(index).cloned()
        } else {
            None
        }
    }) else {
        return;
    };
    let (dialog, app_ctx, jumping) =
        ui::with_ref(|ui| (ui.dialog.clone(), ui.app_ctx.clone(), ui.jumping));
    if jumping {
        return;
    }

    // Option+点击：置顶/取消置顶（置顶项固定落在「常用」段最前）
    if alt {
        let mut cfg = cfg_load();
        let key = sources::normalize_key(&item.path);
        let pinned = cfg
            .pinned
            .iter()
            .any(|p| sources::normalize_key(&p.path) == key);
        if pinned {
            cfg.unpin(&item.path);
        } else {
            cfg.pin(&item.path);
        }
        if let Err(e) = cfg.save() {
            crate::log::warn("config", &format!("保存置顶失败：{e}"));
            set_toast("置顶没保存上（磁盘错误）", ToastKind::Warn);
            return;
        }
        CFG.with(|c| *c.borrow_mut() = cfg);
        refresh_items(app_ctx.as_deref());
        set_toast(
            if pinned {
                "已取消置顶"
            } else {
                "已置顶"
            },
            ToastKind::Info,
        );
        crate::log::info(
            "ui",
            &format!("option 点击切换置顶：{} -> {}", item.path, !pinned),
        );
        return;
    }

    // 点击瞬间再探测一次：浮窗呼出后用户可能才打开上传/选择窗口
    if let Some(d) = dialog.or_else(dialog::probe_dialog) {
        let rows = anchored_rows(mtm, &d, CFG.with(|c| c.borrow().panel_width));
        ui::with(|ui| {
            ui.anchored = true;
            ui.dialog = Some(d.clone());
            ui.max_rows = rows;
            ui.touch();
        });
        let trusted = ax::is_process_trusted_for(Some(&d.host_bundle));
        if !trusted {
            ax::copy_to_clipboard(&item.path);
            state_record(&item.path, &d.host_bundle, false, "clipboard", 0);
            ui::with(|ui| ui.ax_trusted = false);
            set_toast(
                "已复制路径 · 在上传窗口按 ⇧⌘G ⌘V 回车（授权该 App 后可一键跳）",
                ToastKind::Warn,
            );
            crate::log::info(
                "jump",
                &format!("未授权控制「{}」，降级为复制路径", d.host_bundle),
            );
            hide_all(mtm);
            return;
        }
        ui::with(|ui| {
            ui.jumping = true;
            ui.touch();
        });
        crate::log::info_extra(
            "jump",
            "发起跳转",
            serde_json::json!({"path": item.path, "app": d.host_bundle, "host_pid": d.host_pid, "title": d.title}),
        );
        send_jump(Job {
            path: item.path.clone(),
            host_pid: d.host_pid,
            service_pid: d.service_pid,
            app: d.host_bundle.clone(),
        });
        request_redraw();
        return;
    }

    // 没有文件选择窗口：绝不打开 Finder（用户要的是「在上传窗口里一键到达」）
    ax::copy_to_clipboard(&item.path);
    state_record(
        &item.path,
        app_ctx.as_deref().unwrap_or(""),
        false,
        "clipboard",
        0,
    );
    set_toast(
        "已复制路径 · 请先打开上传/选择文件窗口（授权后可一键跳转）",
        ToastKind::Warn,
    );
    crate::log::info(
        "jump",
        &format!("无文件选择窗口，复制路径兜底：{}", item.path),
    );
    hide_all(mtm);
}

fn move_sel(delta: i32) {
    let now = Instant::now();
    ui::with(|ui| {
        if ui.items.is_empty() {
            return;
        }
        let n = ui.items.len();
        let next = match (ui.selected, delta > 0) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(cur), true) => (cur + 1).min(n - 1),
            (Some(cur), false) => cur.saturating_sub(1),
        };
        ui.selected = Some(next);
        let l = ui.view_layout(now);
        if let Some(row) = l.layout.rows.get(next) {
            if row.y < ui.scroll {
                ui.scroll = row.y;
            }
            let bottom = row.y + row.h;
            if bottom > ui.scroll + l.content_view_h {
                ui.scroll = (bottom - l.content_view_h).min(l.max_scroll);
            }
        }
    });
    request_redraw();
}

pub fn on_key_down(keycode: u16, chars: &str) {
    let mtm = mtm();
    let (mode, keyboard) = ui::with_ref(|ui| (ui.mode, ui.keyboard));
    if mode != Mode::List || !keyboard {
        return;
    }
    match keycode {
        53 => hide_all(mtm),
        36 | 76 => {
            if let Some(i) = ui::with_ref(|ui| ui.selected) {
                on_click_row(i, false);
            }
        }
        125 => move_sel(1),
        126 => move_sel(-1),
        _ => {
            if let Some(ch) = chars.chars().next() {
                if ('1'..='9').contains(&ch) {
                    let i = (ch as u8 - b'1') as usize;
                    if i < ui::with_ref(|ui| ui.items.len()) {
                        on_click_row(i, false);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 跳转结果与定时器
// ---------------------------------------------------------------------------

fn drain_done() {
    let mut list = Vec::new();
    DONE_RX.with(|rx| {
        if let Some(r) = rx.borrow().as_ref() {
            while let Ok(d) = r.try_recv() {
                list.push(d);
            }
        }
    });
    for d in list {
        crate::log::info_extra(
            "jump",
            "跳转完成",
            serde_json::json!({
                "ok": d.ok, "method": d.method, "detail": d.detail, "dur_ms": d.dur_ms, "path": d.path,
            }),
        );
        state_record(&d.path, &d.app, d.ok, &d.method, d.dur_ms);
        ui::with(|ui| {
            ui.jumping = false;
            ui.touch();
            if d.ok {
                ui.jump_ok_count += 1;
            } else {
                ui.jump_fail_count += 1;
            }
        });
        if d.ok {
            let app_ctx = ui::with_ref(|u| u.app_ctx.clone());
            refresh_items(app_ctx.as_deref());
        } else {
            let msg = match d.detail.as_str() {
                "ax_not_trusted" => {
                    "未授权控制这个 App（系统设置 → 隐私与安全性 → 系统与 App 保护覆盖）"
                        .to_string()
                }
                "app_not_frontmost" | "host_not_on_top" => "对话框不在最前，未执行跳转".to_string(),
                "goto_field_not_found" => "没能呼出「前往文件夹」输入框".to_string(),
                "value_not_accepted" => "路径没能写进输入框".to_string(),
                "dialog_not_in_ax" => "当前窗口不是系统文件对话框".to_string(),
                "no_focused_element" => "对话框里没有聚焦元素".to_string(),
                other => format!("跳转失败（{other}）"),
            };
            set_toast(&msg, ToastKind::Warn);
        }
        request_redraw();
    }
}

fn timers(mtm: MainThreadMarker, now: Instant) {
    let (mode, jumping, last, capsule_since, collapse_ms, capsule_hide_ms, toast_on) =
        ui::with_ref(|ui| {
            (
                ui.mode,
                ui.jumping,
                ui.last_interaction,
                ui.capsule_since,
                ui.collapse_ms,
                ui.capsule_hide_ms,
                ui.toast.is_some(),
            )
        });
    match mode {
        Mode::List => {
            if !jumping && now.duration_since(last).as_millis() as u64 >= collapse_ms {
                enter_capsule(mtm);
            }
        }
        Mode::Capsule => {
            if capsule_hide_ms > 0 {
                if let Some(t) = capsule_since {
                    if now.duration_since(t).as_millis() as u64 >= capsule_hide_ms {
                        crate::log::debug("ui", "胶囊超时隐藏");
                        hide_all(mtm);
                    }
                }
            }
        }
        Mode::Hidden => {}
    }
    if toast_on && !ui::with_ref(|ui| ui.toast_active(now)) {
        ui::with(|ui| ui.toast = None);
        request_redraw();
    }
}

fn heartbeat(mtm: MainThreadMarker, now: Instant) {
    let cfg = cfg_load();

    // 权限变化（授权/被撤销，无需重启）；有对话框时按目标 App 判定（27.3 按目标授权）
    let host_bundle = ui::with_ref(|u| u.dialog.as_ref().map(|d| d.host_bundle.clone()));
    let trusted = match host_bundle.as_deref() {
        Some(b) => ax::is_process_trusted_for(Some(b)),
        None => ax::is_process_trusted(),
    };
    let perm_changed = ui::with(|ui| {
        if ui.ax_trusted != trusted {
            ui.ax_trusted = trusted;
            true
        } else {
            false
        }
    });
    if perm_changed {
        crate::log::info(
            "ax",
            if trusted {
                "已授权控制目标 App"
            } else {
                "未授权控制目标 App/被撤销"
            },
        );
        request_redraw();
    }

    if !cfg.enabled {
        if ui::with_ref(|ui| ui.mode) != Mode::Hidden {
            hide_all(mtm);
        }
        return;
    }

    // 浮窗失焦 → 隐藏
    let floating_active = ui::with_ref(|ui| ui.mode != Mode::Hidden && !ui.anchored && ui.keyboard);
    if floating_active {
        let app = NSApplication::sharedApplication(mtm);
        if !app.isActive() {
            hide_all(mtm);
            return;
        }
    }

    let detected = dialog::probe_dialog();
    if !PROBE_LOGGED.with(|p| p.replace(true)) {
        crate::log::info(
            "dialog",
            &format!(
                "首次心跳：probe={} mode={:?} auto_popup={}",
                detected
                    .as_ref()
                    .map(|d| format!("{}/{}", d.host_name, d.title))
                    .unwrap_or_else(|| "none".into()),
                ui::with_ref(|ui| ui.mode),
                cfg.auto_popup,
            ),
        );
        let wins: Vec<String> = dialog::list_layer0_windows(6)
            .iter()
            .map(|w| format!("{}:{}[{}x{}]", w.pid, w.title, w.bounds.w, w.bounds.h))
            .collect();
        crate::log::info(
            "dialog",
            &format!(
                "首次心跳窗口栈：focus={:?} wins={}",
                dialog::effective_frontmost_pid(),
                wins.join(" | ")
            ),
        );
    }
    crate::log::debug(
        "dialog",
        &format!(
            "heartbeat probe={} mode={:?} anchored={} auto_popup={}",
            detected
                .as_ref()
                .map(|d| format!("{}/{}", d.host_name, d.title))
                .unwrap_or_else(|| "none".into()),
            ui::with_ref(|ui| ui.mode),
            ui::with_ref(|ui| ui.anchored),
            cfg.auto_popup,
        ),
    );
    match detected {
        Some(d) => {
            let (mode, anchored) = ui::with_ref(|ui| (ui.mode, ui.anchored));
            if anchored {
                ui::with(|ui| {
                    ui.dialog = Some(d);
                    ui.dialog_seen = Some(now);
                });
            } else if (!anchored || mode != Mode::List)
                && cfg.auto_popup
                && !app_off(&cfg, &d)
                && !ui::with_ref(|ui| ui.dialog.as_ref() == Some(&d))
            {
                // 浮窗/胶囊/隐藏态检测到文件选择窗口 → 立刻贴过去（避免一直停在屏幕顶部）
                show_anchored(mtm, d);
            }
        }
        None => {
            let (anchored, seen, jumping) =
                ui::with_ref(|ui| (ui.anchored, ui.dialog_seen, ui.jumping));
            if !anchored {
                return;
            }
            if jumping {
                // 跳转中不判消失，顺延宽限起点
                ui::with(|ui| ui.dialog_seen = Some(now));
            } else if let Some(t) = seen {
                if now.duration_since(t).as_millis() as u64 >= DIALOG_GRACE_MS {
                    crate::log::info("dialog", "对话框已消失（宽限 1.5s 到期），隐藏面板");
                    hide_all(mtm);
                }
            } else {
                hide_all(mtm);
            }
        }
    }
}

/// 检测「再次双击 .app」的唤醒标记（已有实例用它主动亮出浮窗，避免静默无反应）。
fn check_wake() {
    let p = crate::config::data_dir().join("wake");
    let Ok(token) = std::fs::read_to_string(&p) else {
        return;
    };
    let changed = LAST_WAKE.with(|last| {
        if *last.borrow() == token {
            false
        } else {
            *last.borrow_mut() = token;
            true
        }
    });
    if !changed {
        return;
    }
    let _ = std::fs::remove_file(&p);
    let mtm = mtm();
    show_list(mtm, dialog::probe_dialog(), None, None, false);
    set_toast(
        "已唤醒 · 打开上传/选择文件窗口后点列表即可跳转",
        ToastKind::Info,
    );
    crate::log::info("app", "双击 .app 唤醒已有实例");
}

fn on_tick() {
    let mtm = mtm();
    let now = Instant::now();
    TICK_COUNT.with(|c| {
        let n = c.get() + 1;
        c.set(n);
        if n == 1 {
            crate::log::debug("tick", "定时器首次触发");
        }
    });

    // 0) 双击 .app 时若已有实例在跑：由新进程写 wake 标记，这里唤醒浮窗
    check_wake();

    // 0) 双击 .app 后的首次可见反馈：菜单栏常驻程序无 Dock 图标，
    //    必须主动亮一次浮窗，否则用户无法判断到底启动没有。
    if !FIRST_SHOWN.with(|f| f.replace(true)) && std::env::var("RFD_DEMO_SHOW").is_err() {
        show_list(mtm, None, None, None, false);
        set_toast(
            "已启动 · 顶部菜单栏文件夹图标是入口，⌃⌥F 随时呼出",
            ToastKind::Info,
        );
        crate::log::info("app", "首启自动展示浮窗");
    }

    // 1) 热键
    let hk_id = HK_ID.with(|h| h.get());
    for (id, pressed) in super::hotkey::poll_events() {
        if pressed && id == hk_id {
            toggle_floating(mtm, status_anchor());
        }
    }

    // 2) 跳转结果
    drain_done();

    // 3) 心跳（隐藏 500ms / 可见 200ms）
    let mode = ui::with_ref(|ui| ui.mode);
    let interval = if mode == Mode::Hidden {
        BEAT_HIDDEN_MS
    } else {
        BEAT_VISIBLE_MS
    };
    let last = LAST_BEAT.with(|b| b.get());
    let beat = match last {
        None => true,
        Some(t) => now.duration_since(t).as_millis() as u64 >= interval,
    };
    if beat {
        LAST_BEAT.with(|b| b.set(Some(now)));
        heartbeat(mtm, now);
    }

    // 4) 计时器
    if TICK_COUNT.with(|c| c.get()) % 5 == 1 {
        let (m, li, cm) = ui::with_ref(|u| (u.mode, u.last_interaction, u.collapse_ms));
        crate::log::debug_extra(
            "tick",
            "trace",
            serde_json::json!({"mode": format!("{m:?}"), "since_last_ms": now.duration_since(li).as_millis() as u64, "collapse_ms": cm, "jumping": ui::with_ref(|u| u.jumping)}),
        );
    }
    timers(mtm, now);

    // 5) 可见时跟随（对话框移动/高度变化）
    if ui::with_ref(|ui| ui.mode) != Mode::Hidden {
        apply_frame(mtm);
    }
    demo_hooks(mtm);
    flush_redraw();
}

// ---------------------------------------------------------------------------
// 状态栏与菜单
// ---------------------------------------------------------------------------

pub struct RFDelegateIvars {
    _dummy: Cell<u8>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RFDelegate"]
    #[ivars = RFDelegateIvars]
    pub struct RFDelegate;

    impl RFDelegate {
        #[unsafe(method(tick:))]
        fn tick(&self, _timer: &NSTimer) {
            on_tick();
        }

        #[unsafe(method(statusClicked:))]
        fn status_clicked(&self, _sender: Option<&AnyObject>) {
            let mtm = mtm();
            let app = NSApplication::sharedApplication(mtm);
            let mut right = false;
            if let Some(e) = app.currentEvent() {
                let t = e.r#type();
                if t == NSEventType::RightMouseUp || t == NSEventType::RightMouseDown {
                    right = true;
                }
                if e.modifierFlags().contains(NSEventModifierFlags::Control) {
                    right = true;
                }
            }
            if right {
                popup_menu();
            } else {
                toggle_floating(mtm, status_anchor());
            }
        }

        #[unsafe(method(menuShow:))]
        fn menu_show(&self, _sender: Option<&AnyObject>) {
            let mtm = mtm();
            toggle_floating(mtm, status_anchor());
        }

        #[unsafe(method(menuToggleAutoPopup:))]
        fn menu_toggle_auto_popup(&self, _sender: Option<&AnyObject>) {
            let mut cfg = cfg_load();
            cfg.auto_popup = !cfg.auto_popup;
            match cfg.save() {
                Ok(()) => {
                    crate::log::info("config", &format!("菜单切换 auto_popup={}", cfg.auto_popup));
                    CFG.with(|c| *c.borrow_mut() = cfg);
                }
                Err(e) => {
                    crate::log::warn("config", &format!("保存 auto_popup 失败：{e}"));
                    PENDING_TOAST.with(|p| *p.borrow_mut() = Some(("设置没保存上（磁盘错误）".into(), ToastKind::Warn)));
                }
            }
            refresh_menu_checks();
        }

        #[unsafe(method(menuToggleLaunchAtLogin:))]
        fn menu_toggle_launch(&self, _sender: Option<&AnyObject>) {
            let want = !launch::is_enabled();
            match launch::set_enabled(want) {
                Ok(()) => {
                    let mut cfg = cfg_load();
                    cfg.launch_at_login = want;
                    if let Err(e) = cfg.save() {
                        crate::log::warn("config", &format!("保存 launch_at_login 失败：{e}"));
                    }
                    CFG.with(|c| *c.borrow_mut() = cfg);
                }
                Err(e) => {
                    crate::log::warn("launch", &format!("切换登录自启失败：{e}"));
                    PENDING_TOAST.with(|p| {
                        *p.borrow_mut() = Some((format!("登录时启动没设上：{e}"), ToastKind::Warn));
                    });
                }
            }
            refresh_menu_checks();
        }

        #[unsafe(method(menuOpenAx:))]
        fn menu_open_ax(&self, _sender: Option<&AnyObject>) {
            open_ax_settings();
        }

        #[unsafe(method(menuQuit:))]
        fn menu_quit(&self, _sender: Option<&AnyObject>) {
            crate::log::info("app", "菜单退出");
            let mtm = mtm();
            NSApplication::sharedApplication(mtm).terminate(None);
        }
    }

    unsafe impl NSObjectProtocol for RFDelegate {}
);

fn ensure_delegate(mtm: MainThreadMarker) -> Retained<RFDelegate> {
    DELEGATE.with(|d| {
        let mut g = d.borrow_mut();
        if let Some(x) = g.as_ref() {
            return x.clone();
        }
        let obj = RFDelegate::alloc(mtm).set_ivars(RFDelegateIvars {
            _dummy: Cell::new(0),
        });
        let obj: Retained<RFDelegate> = unsafe { msg_send![super(obj), init] };
        *g = Some(obj.clone());
        obj
    })
}

fn setup_status_item(mtm: MainThreadMarker) {
    let delegate = ensure_delegate(mtm);
    let bar = NSStatusBar::systemStatusBar();
    let item = bar.statusItemWithLength(NSVariableStatusItemLength);
    if let Some(btn) = item.button(mtm) {
        if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str("folder.fill"),
            Some(&NSString::from_str("最近文件夹快跳")),
        ) {
            img.setTemplate(true);
            btn.setImage(Some(&img));
        }
        btn.setToolTip(Some(&NSString::from_str(
            "最近文件夹快跳 · 左键呼出列表，右键菜单",
        )));
        unsafe {
            btn.setTarget(Some(any(&*delegate)));
            btn.setAction(Some(sel!(statusClicked:)));
        }
        btn.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
    }
    STATUS.with(|s| *s.borrow_mut() = Some(item));
}

fn build_menu(mtm: MainThreadMarker) -> (Retained<NSMenu>, Vec<Retained<NSMenuItem>>) {
    let delegate = ensure_delegate(mtm);
    let menu = NSMenu::new(mtm);
    let add = |title: &str, sel: objc2::runtime::Sel| -> Retained<NSMenuItem> {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(sel),
                &NSString::from_str(""),
            )
        };
        unsafe { item.setTarget(Some(any(&*delegate))) };
        menu.addItem(&item);
        item
    };
    let _show = add("呼出浮窗", sel!(menuShow:));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    let auto_item = add("自动弹出列表", sel!(menuToggleAutoPopup:));
    let launch_item = add("登录时启动", sel!(menuToggleLaunchAtLogin:));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    let _ax = add("控制权限设置…", sel!(menuOpenAx:));
    let _quit = add("退出", sel!(menuQuit:));
    (menu, vec![auto_item, launch_item])
}

fn setup_menu(mtm: MainThreadMarker) {
    let (menu, items) = build_menu(mtm);
    MENU.with(|m| *m.borrow_mut() = Some(menu));
    MENU_ITEMS.with(|mi| *mi.borrow_mut() = items);
    refresh_menu_checks();
}

fn refresh_menu_checks() {
    let cfg = cfg_get();
    let launch_on = launch::is_enabled();
    MENU_ITEMS.with(|mi| {
        let items = mi.borrow();
        if let Some(auto_item) = items.first() {
            auto_item.setState(if cfg.auto_popup {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
        if let Some(launch_item) = items.get(1) {
            launch_item.setState(if launch_on {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
    });
}

fn popup_menu() {
    refresh_menu_checks();
    let mtm = mtm();
    STATUS.with(|s| {
        let sb = s.borrow();
        let Some(item) = sb.as_ref() else {
            return;
        };
        let Some(btn) = item.button(mtm) else {
            return;
        };
        MENU.with(|m| {
            if let Some(menu) = m.borrow().as_ref() {
                menu.popUpMenuPositioningItem_atLocation_inView(
                    None,
                    objc2_foundation::NSPoint::new(0.0, 0.0),
                    Some(&btn),
                );
            }
        });
    });
}

// ---------------------------------------------------------------------------
// 启动
// ---------------------------------------------------------------------------

fn spawn_worker() -> (Sender<Job>, Receiver<Done>) {
    let (job_tx, job_rx) = std::sync::mpsc::channel::<Job>();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<Done>();
    let spawned = std::thread::Builder::new()
        .name("rfd-jump".into())
        .spawn(move || {
            for job in job_rx {
                let out = ax::jump(job.host_pid, job.service_pid, &job.path);
                let done = Done {
                    path: job.path,
                    app: job.app,
                    ok: out.ok,
                    method: out.method,
                    detail: out.detail,
                    dur_ms: out.dur_ms,
                };
                if done_tx.send(done).is_err() {
                    break;
                }
            }
        });
    if let Err(e) = spawned {
        crate::log::warn("jump", &format!("启动跳转 worker 失败：{e}"));
    }
    (job_tx, done_rx)
}

pub fn run_gui() -> i32 {
    let lock_path = crate::config::lock_path();
    let _lock = match InstanceLock::acquire(&lock_path) {
        Ok(l) => l,
        Err(pid) => {
            // 不静默退出：写唤醒标记，运行中的实例会在 0.1s 内亮出浮窗
            let token = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos().to_string())
                .unwrap_or_else(|_| "wake".into());
            let woken = std::fs::write(crate::config::data_dir().join("wake"), token).is_ok();
            if pid > 0 {
                println!(
                    "已在运行 (pid={pid}){}",
                    if woken { "，已唤醒浮窗" } else { "" }
                );
            } else {
                println!("已在运行{}", if woken { "，已唤醒浮窗" } else { "" });
            }
            return 0;
        }
    };

    let mtm = MainThreadMarker::new().expect("必须在主线程启动");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let cfg = cfg_load();
    ST.with(|s| *s.borrow_mut() = crate::state::State::load());
    ui::with(|ui| {
        ui.ax_trusted = ax::is_process_trusted();
        ui.panel_w = cfg.panel_width;
        ui.collapse_ms = cfg.collapse_after_ms;
        ui.capsule_hide_ms = cfg.capsule_hide_after_ms;
    });

    if !panel::ensure_panel(mtm) {
        crate::log::warn("app", "面板已存在（重复初始化？）");
    }

    let (tx, rx) = spawn_worker();
    JOB_TX.with(|x| *x.borrow_mut() = Some(tx));
    DONE_RX.with(|x| *x.borrow_mut() = Some(rx));

    if let Some(spec) = cfg.get_hotkey() {
        match super::hotkey::register(&spec) {
            Ok(h) => {
                HK_ID.with(|i| i.set(h.id()));
                crate::log::info("hotkey", &format!("热键已注册 {}", spec.canonical()));
                HOTKEY.with(|x| *x.borrow_mut() = Some(h));
            }
            Err(e) => {
                crate::log::warn("hotkey", &format!("热键注册失败：{e}"));
            }
        }
    }

    setup_status_item(mtm);
    setup_menu(mtm);

    let delegate = ensure_delegate(mtm);
    let timer = unsafe {
        NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
            TICK_SECS,
            any(&*delegate),
            sel!(tick:),
            None,
            true,
        )
    };
    TIMER.with(|t| *t.borrow_mut() = Some(timer));

    if !ax::is_process_trusted() && !PROMPTED.with(|p| p.replace(true)) {
        ax::open_accessibility_settings();
        crate::log::info(
            "ax",
            "首次启动未授权控制权限，已打开系统与 App 保护覆盖设置",
        );
    }

    crate::log::info(
        "app",
        &format!(
            "启动完成 v{} pid={}",
            crate::cli::VERSION,
            std::process::id()
        ),
    );
    STARTED_AT.with(|t| t.set(Some(Instant::now())));
    app.run();
    crate::log::info("app", "事件循环退出");
    0
}

/// 供 `--demo` 渲染模型复用：返回当前候选（含分组分段的展示模型）。
pub fn demo_rows(app: Option<&str>) -> Vec<RankedItem> {
    let cfg = cfg_get();
    let now = now_secs();
    ST.with(|s| {
        let st = s.borrow();
        let rep = sources::collect(&cfg, &st, now);
        crate::rank::rank(rep.items, &cfg, &st, app, now).items
    })
}
