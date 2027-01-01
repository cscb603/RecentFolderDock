//! 面板窗口（NSPanel 子类）+ 自绘视图（NSView 子类）+ 屏幕定位。
//! 线程铁律：只在主线程创建/操作。

use super::dialog::{DialogInfo, WsRect};
use super::ui::{self, Rect, CAPSULE_H, CAPSULE_W, PANEL_RADIUS};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSAutoresizingMaskOptions,
    NSBackingStoreType, NSColor, NSCursor, NSEvent, NSEventModifierFlags, NSFloatingWindowLevel,
    NSPanel, NSScreen, NSTrackingArea, NSTrackingAreaOptions, NSView, NSVisualEffectBlendingMode,
    NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use objc2_foundation::{NSObjectProtocol, NSPoint, NSRect, NSSize};
use std::cell::{Cell, RefCell};

#[inline]
fn any<T: objc2::Message + ?Sized>(obj: &T) -> &AnyObject {
    unsafe { &*(obj as *const T as *const AnyObject) }
}

thread_local! {
    static POINTER_HAND: Cell<bool> = const { Cell::new(false) };
}

/// 光标切换成「小手」或箭头；只在状态变化时真正调用 AppKit。
fn set_pointer(hand: bool) {
    let changed = POINTER_HAND.with(|p| {
        if p.get() == hand {
            false
        } else {
            p.set(hand);
            true
        }
    });
    if changed {
        if hand {
            NSCursor::pointingHandCursor().set();
        } else {
            NSCursor::arrowCursor().set();
        }
    }
}

// ---------------------------------------------------------------------------
// RFPanel：可切换为「绝不成为 key」或「可成为 key」
// ---------------------------------------------------------------------------

pub struct RFPanelIvars {
    pub can_key: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "RFPanel"]
    #[ivars = RFPanelIvars]
    pub struct RFPanel;

    impl RFPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            self.ivars().can_key.get()
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }
    }

    unsafe impl NSObjectProtocol for RFPanel {}
);

// ---------------------------------------------------------------------------
// RFView：自绘 + 鼠标/滚轮/键盘
// ---------------------------------------------------------------------------

pub struct RFViewIvars {
    _tracking: RefCell<Option<Retained<NSTrackingArea>>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "RFView"]
    #[ivars = RFViewIvars]
    pub struct RFView;

    impl RFView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            super::draw::draw_view(self);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let p = self.convertPoint_fromView(event.locationInWindow(), None);
            let alt = event.modifierFlags().contains(NSEventModifierFlags::Option);
            let hit = ui::with(|ui| {
                ui.touch();
                let now = std::time::Instant::now();
                let l = ui.view_layout(now);
                ui::hit_test(ui, &l, p.x, p.y)
            });
            match hit {
                ui::Hit::Row(i) => super::app::on_click_row(i, alt),
                ui::Hit::Capsule => super::app::expand_from_capsule(),
                ui::Hit::Banner => super::app::open_ax_settings(),
                ui::Hit::Toast => super::app::dismiss_toast(),
                _ => {}
            }
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let p = self.convertPoint_fromView(event.locationInWindow(), None);
            let (changed, hand) = ui::with(|ui| {
                ui.touch();
                let now = std::time::Instant::now();
                let l = ui.view_layout(now);
                let hit = ui::hit_test(ui, &l, p.x, p.y);
                let hover = match hit {
                    ui::Hit::Row(i) => Some(i),
                    _ => None,
                };
                let cap = matches!(hit, ui::Hit::Capsule);
                let hand = matches!(
                    hit,
                    ui::Hit::Row(_) | ui::Hit::Capsule | ui::Hit::Banner
                );
                let mut changed = false;
                if ui.hover != hover {
                    ui.hover = hover;
                    changed = true;
                }
                if ui.capsule_hover != cap {
                    ui.capsule_hover = cap;
                    changed = true;
                }
                (changed, hand)
            });
            set_pointer(hand);
            if changed {
                self.setNeedsDisplay(true);
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            let changed = ui::with(|ui| {
                let mut changed = false;
                if ui.hover.is_some() {
                    ui.hover = None;
                    changed = true;
                }
                if ui.capsule_hover {
                    ui.capsule_hover = false;
                    changed = true;
                }
                changed
            });
            set_pointer(false);
            if changed {
                self.setNeedsDisplay(true);
            }
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let dy = event.scrollingDeltaY();
            let precise = event.hasPreciseScrollingDeltas();
            let delta = if precise { dy } else { dy * 12.0 };
            let changed = ui::with(|ui| {
                ui.touch();
                let now = std::time::Instant::now();
                let l = ui.view_layout(now);
                if l.max_scroll <= 0.0 {
                    return false;
                }
                let new_scroll = (ui.scroll - delta).clamp(0.0, l.max_scroll);
                if (new_scroll - ui.scroll).abs() > 0.01 {
                    ui.scroll = new_scroll;
                    true
                } else {
                    false
                }
            });
            if changed {
                self.setNeedsDisplay(true);
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let keycode = event.keyCode();
            let chars = event
                .charactersIgnoringModifiers()
                .map(|s| s.to_string())
                .unwrap_or_default();
            super::app::on_key_down(keycode, &chars);
        }
    }

    unsafe impl NSObjectProtocol for RFView {}
);

impl RFView {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<RFView> {
        let this = RFView::alloc(mtm).set_ivars(RFViewIvars {
            _tracking: RefCell::new(None),
        });
        let view: Retained<RFView> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let opts = NSTrackingAreaOptions::ActiveAlways
            | NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::InVisibleRect;
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                frame,
                opts,
                Some(any(&*view)),
                None,
            )
        };
        view.addTrackingArea(&area);
        *view.ivars()._tracking.borrow_mut() = Some(area);
        view
    }
}

// ---------------------------------------------------------------------------
// 窗口句柄
// ---------------------------------------------------------------------------

pub struct PanelHandles {
    pub panel: Retained<RFPanel>,
    pub view: Retained<RFView>,
    pub fx: Retained<NSVisualEffectView>,
}

thread_local! {
    static HANDLES: RefCell<Option<PanelHandles>> = const { RefCell::new(None) };
}

pub fn with_handles<R>(f: impl FnOnce(&PanelHandles) -> R) -> Option<R> {
    HANDLES.with(|h| h.borrow().as_ref().map(f))
}

/// 创建面板（幂等）。必须在主线程、NSApplication 初始化之后调用。
pub fn ensure_panel(mtm: MainThreadMarker) -> bool {
    HANDLES.with(|h| {
        let mut g = h.borrow_mut();
        if g.is_some() {
            return false;
        }
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(340.0, 140.0));
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        let this = RFPanel::alloc(mtm).set_ivars(RFPanelIvars {
            can_key: Cell::new(false),
        });
        let panel: Retained<RFPanel> = unsafe {
            msg_send![
                super(this),
                initWithContentRect: frame,
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: false
            ]
        };
        panel.setLevel(NSFloatingWindowLevel);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(true);
        panel.setHidesOnDeactivate(false);
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setAcceptsMouseMovedEvents(true);
        panel.setBecomesKeyOnlyIfNeeded(true);

        let fx = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), frame);
        fx.setMaterial(NSVisualEffectMaterial::Popover);
        fx.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        fx.setState(NSVisualEffectState::Active);
        fx.setWantsLayer(true);
        if let Some(layer) = fx.layer() {
            layer.setCornerRadius(PANEL_RADIUS);
            layer.setMasksToBounds(true);
        }

        let view = RFView::new(mtm, frame);
        view.setWantsLayer(true);
        fx.addSubview(&view);
        panel.setContentView(Some(&fx));

        *g = Some(PanelHandles { panel, view, fx });
        true
    })
}

pub fn set_frame(rect: Rect) {
    with_handles(|h| {
        let ns = NSRect::new(
            NSPoint::new(rect.x, rect.y),
            NSSize::new(rect.w.max(1.0), rect.h.max(1.0)),
        );
        h.panel.setFrame_display(ns, true);
        h.view.setFrame(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(rect.w.max(1.0), rect.h.max(1.0)),
        ));
        h.view.setNeedsDisplay(true);
    });
}

pub fn order_front() {
    with_handles(|h| {
        h.panel.orderFrontRegardless();
    });
}

pub fn order_out() {
    with_handles(|h| {
        h.panel.orderOut(None);
    });
}

pub fn set_can_key(can: bool, make_key: bool, mtm: MainThreadMarker) {
    with_handles(|h| {
        h.panel.ivars().can_key.set(can);
        if make_key {
            let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
            h.panel.makeKeyAndOrderFront(None);
            h.panel.makeFirstResponder(Some(&h.view));
        }
    });
}

/// 显式指定面板外观（auto 时由调用方按系统外观推算后传入）。
pub fn set_appearance(dark: bool) {
    let name = if dark {
        unsafe { NSAppearanceNameDarkAqua }
    } else {
        unsafe { NSAppearanceNameAqua }
    };
    let Some(app) = NSAppearance::appearanceNamed(name) else {
        return;
    };
    with_handles(|h| unsafe {
        let _: () = msg_send![&*h.panel, setAppearance: &*app];
    });
}

pub fn redraw() {
    with_handles(|h| {
        h.view.setNeedsDisplay(true);
    });
}

pub fn is_visible() -> bool {
    with_handles(|h| h.panel.isVisible()).unwrap_or(false)
}

// ---------------------------------------------------------------------------
// 屏幕几何（Cocoa 坐标：主屏左下原点，y 向上）
// ---------------------------------------------------------------------------

/// 主屏高度（WindowServer 坐标 → Cocoa 坐标换算用）。
pub fn primary_screen_height(mtm: MainThreadMarker) -> f64 {
    NSScreen::screens(mtm).objectAtIndex(0).frame().size.height
}

fn screen_count(mtm: MainThreadMarker) -> usize {
    NSScreen::screens(mtm).count()
}

fn screen_visible_frame(mtm: MainThreadMarker, idx: usize) -> Rect {
    let f = NSScreen::screens(mtm).objectAtIndex(idx).visibleFrame();
    Rect::new(f.origin.x, f.origin.y, f.size.width, f.size.height)
}

fn screen_full_frame(mtm: MainThreadMarker, idx: usize) -> Rect {
    let f = NSScreen::screens(mtm).objectAtIndex(idx).frame();
    Rect::new(f.origin.x, f.origin.y, f.size.width, f.size.height)
}

/// 包含某点（Cocoa 坐标）的屏幕的可见区域；找不到则退回主屏。
pub fn visible_frame_containing(mtm: MainThreadMarker, x: f64, y: f64) -> Rect {
    let n = screen_count(mtm);
    for i in 0..n {
        let f = screen_full_frame(mtm, i);
        if x >= f.x && x <= f.max_x() && y >= f.y && y <= f.max_y() {
            return screen_visible_frame(mtm, i);
        }
    }
    screen_visible_frame(mtm, 0)
}

/// 鼠标所在屏幕的可见区域。
pub fn visible_frame_with_mouse(mtm: MainThreadMarker) -> Rect {
    // NSEvent::mouseLocation 是 Cocoa 全局坐标
    let loc = NSEvent::mouseLocation();
    let n = screen_count(mtm);
    for i in 0..n {
        let f = screen_full_frame(mtm, i);
        if loc.x >= f.x && loc.x <= f.max_x() && loc.y >= f.y && loc.y <= f.max_y() {
            return screen_visible_frame(mtm, i);
        }
    }
    screen_visible_frame(mtm, 0)
}

/// WindowServer 矩形（主屏左上原点 y 向下）→ Cocoa 矩形（主屏左下原点 y 向上）。
pub fn ws_to_cocoa(ws: WsRect, primary_h: f64) -> Rect {
    Rect::new(ws.x, primary_h - ws.y - ws.h, ws.w, ws.h)
}

pub fn dialog_rect_cocoa(d: &DialogInfo, primary_h: f64) -> Rect {
    ws_to_cocoa(d.bounds, primary_h)
}

fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    if hi < lo {
        lo
    } else {
        v.max(lo).min(hi)
    }
}

/// 把尺寸 (w,h) 贴到锚点矩形旁：右 → 左 → 下 → 上，优先选能完整放下、不遮挡对话框内容的一侧。
/// 四侧都放不下时退到空间较大的一侧并夹进可见区（配合 anchored_rows 压缩高度尽量避免重叠）。
pub fn place_near(anchor: Rect, w: f64, h: f64, vis: Rect, gap: f64) -> Rect {
    let pad = 8.0;
    let clamp_x = |x: f64| clamp(x, vis.min_x() + pad, vis.max_x() - w - pad);
    let clamp_y = |y: f64| clamp(y, vis.min_y() + pad, vis.max_y() - h - pad);
    // 优先级：右 > 左 > 下 > 上（左右不挡文件列表；下方最自然）
    let right_x = anchor.max_x() + gap;
    if right_x + w <= vis.max_x() - pad {
        return Rect::new(right_x, clamp_y(anchor.min_y()), w, h);
    }
    let left_x = anchor.min_x() - gap - w;
    if left_x >= vis.min_x() + pad {
        return Rect::new(left_x, clamp_y(anchor.min_y()), w, h);
    }
    let below_y = anchor.min_y() - gap - h;
    if below_y >= vis.min_y() + pad {
        return Rect::new(clamp_x(anchor.x), below_y, w, h);
    }
    let above_y = anchor.max_y() + gap;
    if above_y + h <= vis.max_y() - pad {
        return Rect::new(clamp_x(anchor.x), above_y, w, h);
    }
    let space_below = anchor.min_y() - vis.min_y();
    let space_above = vis.max_y() - anchor.max_y();
    let y = if space_below >= space_above {
        clamp_y(below_y)
    } else {
        clamp_y(above_y)
    };
    Rect::new(clamp_x(anchor.x), y, w, h)
}

/// 无锚点（热键）：鼠标所在屏顶部居中偏上。
pub fn place_floating_top(vis: Rect, w: f64, h: f64) -> Rect {
    let x = vis.center_x() - w / 2.0;
    let y = vis.max_y() - 8.0 - h;
    Rect::new(x, y, w, h)
}

/// 胶囊：贴对话框/锚点左下角。
pub fn place_capsule(anchor: Rect, vis: Rect, gap: f64) -> Rect {
    let x = clamp(anchor.x, vis.min_x() + 8.0, vis.max_x() - CAPSULE_W - 8.0);
    let below = anchor.min_y() - gap - CAPSULE_H;
    let y = if below >= vis.min_y() + 8.0 {
        below
    } else {
        let above = anchor.max_y() + gap;
        clamp(above, vis.min_y() + 8.0, vis.max_y() - CAPSULE_H - 8.0)
    };
    Rect::new(x, y, CAPSULE_W, CAPSULE_H)
}

/// 托盘图标矩形（Cocoa 坐标）：托盘的 rect 是物理像素，需要除以缩放；用不到时退回 null。
pub fn tray_rect_to_cocoa(
    mtm: MainThreadMarker,
    px_x: f64,
    px_y: f64,
    px_w: f64,
    px_h: f64,
) -> Rect {
    let scale = NSScreen::screens(mtm)
        .objectAtIndex(0)
        .backingScaleFactor()
        .max(1.0);
    let _ = px_w;
    let _ = px_h;
    let x = px_x / scale;
    let y = px_y / scale;
    // CG 坐标（主屏左上原点）→ Cocoa
    let primary_h = primary_screen_height(mtm);
    Rect::new(x, primary_h - y, 24.0, 24.0)
}

pub fn screen_visible_for_rect(mtm: MainThreadMarker, r: Rect) -> Rect {
    visible_frame_containing(mtm, r.center_x(), r.y + r.h / 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_to_cocoa_flip() {
        let r = ws_to_cocoa(
            WsRect {
                x: 100.0,
                y: 50.0,
                w: 800.0,
                h: 600.0,
            },
            900.0,
        );
        assert_eq!(r, Rect::new(100.0, 250.0, 800.0, 600.0));
    }

    #[test]
    fn place_prefers_below() {
        let vis = Rect::new(0.0, 0.0, 1440.0, 875.0);
        let anchor = Rect::new(200.0, 500.0, 900.0, 300.0); // 对话框
        let r = place_near(anchor, 340.0, 200.0, vis, 8.0);
        assert_eq!(r.y, 500.0 - 8.0 - 200.0);
        assert_eq!(r.x, 200.0);
    }

    #[test]
    fn place_flips_above_when_no_room() {
        let vis = Rect::new(0.0, 0.0, 1440.0, 875.0);
        let anchor = Rect::new(200.0, 100.0, 900.0, 100.0);
        let r = place_near(anchor, 340.0, 200.0, vis, 8.0);
        assert_eq!(r.y, 200.0 + 8.0);
    }

    #[test]
    fn place_prefers_right_when_fits() {
        let vis = Rect::new(0.0, 0.0, 1440.0, 875.0);
        let anchor = Rect::new(100.0, 500.0, 600.0, 200.0);
        let r = place_near(anchor, 340.0, 200.0, vis, 8.0);
        assert_eq!(r.x, 100.0 + 600.0 + 8.0);
        assert!(r.min_x() >= anchor.max_x(), "不遮挡对话框");
    }

    #[test]
    fn place_prefers_free_side_over_overlap() {
        let vis = Rect::new(0.0, 0.0, 1440.0, 875.0);
        let anchor = Rect::new(1300.0, 500.0, 900.0, 300.0);
        let r = place_near(anchor, 340.0, 200.0, vis, 8.0);
        assert_eq!(r.x, 1300.0 - 8.0 - 340.0);
        assert!(r.max_x() <= anchor.min_x(), "不遮挡对话框");
    }

    #[test]
    fn capsule_follows_anchor() {
        let vis = Rect::new(0.0, 0.0, 1440.0, 875.0);
        let anchor = Rect::new(100.0, 400.0, 700.0, 300.0);
        let r = place_capsule(anchor, vis, 8.0);
        assert_eq!(r.x, 100.0);
        assert_eq!(r.y, 400.0 - 8.0 - CAPSULE_H);
        assert_eq!((r.w, r.h), (CAPSULE_W, CAPSULE_H));
    }

    #[test]
    fn floating_top_centered() {
        let vis = Rect::new(0.0, 0.0, 1440.0, 875.0);
        let r = place_floating_top(vis, 340.0, 200.0);
        assert_eq!(r.x, 720.0 - 170.0);
        assert_eq!(r.y, 875.0 - 8.0 - 200.0);
    }
}
