//! 自绘：列表（头部/权限条/段头/行/toast）与胶囊。
//! 绘制全部在主线程、RFView.drawRect 内。
//!
//! 配色：浅色 / 深色成对设计（见 `palette`）——灰蓝墨色系，不刺眼、不死黑；
//! 行做隔行深浅（zebra），正文与路径对比度明确；长路径中间省略（保留两头）。

use super::panel::RFView;
use super::ui::{
    self, Mode, Rect, ToastKind, ViewLayout, BANNER_H, HEADER_H, PANEL_RADIUS, ROW_H, SEC_H,
    TOAST_H,
};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::AnyThread;
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing, NSBezierPath, NSColor, NSCompositingOperation, NSFont,
    NSFontAttributeName, NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold,
    NSForegroundColorAttributeName, NSGraphicsContext, NSImage,
};
use objc2_foundation::{
    NSAttributedString, NSAttributedStringKey, NSDictionary, NSPoint, NSRect, NSSize, NSString,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Instant;

thread_local! {
    static ICON_CACHE: RefCell<HashMap<String, Option<Retained<NSImage>>>> =
        RefCell::new(HashMap::new());
}

pub fn invalidate_icon_cache() {
    ICON_CACHE.with(|c| c.borrow_mut().clear());
}

fn any<T: objc2::Message + ?Sized>(obj: &T) -> &AnyObject {
    unsafe { &*(obj as *const T as *const AnyObject) }
}

fn srgb(r: f64, g: f64, b: f64, a: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a)
}

/// 成对配色（浅色 / 深色）。灰蓝墨色为基调，避免纯白刺眼与纯黑死沉。
struct Pal {
    /// 面板整体薄底色（压在毛玻璃上统一冷暖）
    tint: Retained<NSColor>,
    /// 隔行深浅（zebra）
    zebra: Retained<NSColor>,
    hover: Retained<NSColor>,
    selected: Retained<NSColor>,
    name: Retained<NSColor>,
    sub: Retained<NSColor>,
    section: Retained<NSColor>,
    title: Retained<NSColor>,
    outline: Retained<NSColor>,
    sep: Retained<NSColor>,
    capsule_bg: Retained<NSColor>,
    capsule_hover: Retained<NSColor>,
    capsule_fg: Retained<NSColor>,
    capsule_stroke: Retained<NSColor>,
    accent: Retained<NSColor>,
}

fn palette(dark: bool) -> Pal {
    let accent = NSColor::controlAccentColor();
    if dark {
        Pal {
            tint: srgb(0.070, 0.085, 0.110, 0.28),
            zebra: srgb(1.0, 1.0, 1.0, 0.045),
            hover: srgb(1.0, 1.0, 1.0, 0.10),
            selected: accent.colorWithAlphaComponent(0.26),
            name: NSColor::labelColor(),
            sub: srgb(0.91, 0.93, 0.96, 0.70),
            section: srgb(0.86, 0.89, 0.93, 0.60),
            title: srgb(0.90, 0.92, 0.96, 0.84),
            outline: srgb(1.0, 1.0, 1.0, 0.10),
            sep: srgb(1.0, 1.0, 1.0, 0.12),
            capsule_bg: srgb(0.215, 0.275, 0.355, 0.95),
            capsule_hover: srgb(0.270, 0.340, 0.430, 0.97),
            capsule_fg: srgb(0.955, 0.965, 0.980, 1.0),
            capsule_stroke: srgb(1.0, 1.0, 1.0, 0.16),
            accent,
        }
    } else {
        Pal {
            tint: srgb(0.975, 0.982, 0.990, 0.34),
            zebra: srgb(0.14, 0.19, 0.26, 0.05),
            hover: srgb(0.12, 0.17, 0.24, 0.09),
            selected: accent.colorWithAlphaComponent(0.18),
            name: NSColor::labelColor(),
            sub: srgb(0.20, 0.25, 0.32, 0.64),
            section: srgb(0.22, 0.27, 0.34, 0.56),
            title: srgb(0.17, 0.22, 0.29, 0.82),
            outline: srgb(0.08, 0.12, 0.18, 0.10),
            sep: srgb(0.10, 0.14, 0.20, 0.12),
            capsule_bg: srgb(0.165, 0.220, 0.295, 0.95),
            capsule_hover: srgb(0.215, 0.280, 0.365, 0.97),
            capsule_fg: srgb(0.975, 0.980, 0.988, 1.0),
            capsule_stroke: srgb(1.0, 1.0, 1.0, 0.14),
            accent,
        }
    }
}

fn attr_string(text: &str, font: &NSFont, color: &NSColor) -> Retained<NSAttributedString> {
    let keys: [&NSAttributedStringKey; 2] =
        unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
    let vals: [&AnyObject; 2] = [any(font), any(color)];
    let attrs: Retained<NSDictionary<NSAttributedStringKey, AnyObject>> =
        NSDictionary::from_slices(&keys, &vals);
    unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(text),
            Some(&attrs),
        )
    }
}

fn measure(text: &str, font: &NSFont) -> f64 {
    if text.is_empty() {
        return 0.0;
    }
    let a = attr_string(text, font, &NSColor::labelColor());
    a.size().width
}

fn draw_text_at(text: &str, x: f64, y: f64, font: &NSFont, color: &NSColor) {
    if text.is_empty() {
        return;
    }
    let a = attr_string(text, font, color);
    a.drawAtPoint(NSPoint::new(x, y));
}

fn draw_text_right(text: &str, right_x: f64, y: f64, font: &NSFont, color: &NSColor) {
    let w = measure(text, font);
    draw_text_at(text, right_x - w, y, font, color);
}

fn draw_text_centered(text: &str, cx: f64, y: f64, font: &NSFont, color: &NSColor) {
    let w = measure(text, font);
    draw_text_at(text, cx - w / 2.0, y, font, color);
}

fn fill_rounded(r: Rect, radius: f64, color: &NSColor) {
    color.setFill();
    let nr = NSRect::new(NSPoint::new(r.x, r.y), NSSize::new(r.w, r.h));
    let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(nr, radius, radius);
    path.fill();
}

fn fill_rect(r: Rect, color: &NSColor) {
    color.setFill();
    let nr = NSRect::new(NSPoint::new(r.x, r.y), NSSize::new(r.w, r.h));
    NSBezierPath::fillRect(nr);
}

fn stroke_rounded(r: Rect, radius: f64, width: f64, color: &NSColor) {
    let nr = NSRect::new(NSPoint::new(r.x, r.y), NSSize::new(r.w, r.h));
    let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(nr, radius, radius);
    path.setLineWidth(width);
    color.setStroke();
    path.stroke();
}

/// 统一用系统通用文件夹符号，绝不按真实路径取图标。
/// 关键：NSWorkspace.iconForFile 会触盘并触发 macOS TCC「访问文稿/下载」弹窗，
/// 首次呼出浮窗时弹系统权限框会把整个界面挡住（已实测复现）。
fn icon_for(_path: &str) -> Option<Retained<NSImage>> {
    ICON_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(img) = c.get("__folder_symbol__") {
            return img.clone();
        }
        let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str("folder"),
            Some(&NSString::from_str("文件夹")),
        )
        .or_else(|| NSImage::imageNamed(&NSString::from_str("NSFolder")));
        c.insert("__folder_symbol__".to_string(), img.clone());
        img
    })
}

pub fn draw_view(view: &RFView) {
    let bounds = view.bounds();
    let now = Instant::now();
    ui::with(|ui| {
        let l = ui.view_layout(now);
        let full = Rect::new(
            bounds.origin.x,
            bounds.origin.y,
            bounds.size.width,
            bounds.size.height,
        );
        let pal = palette(ui.dark);
        match ui.mode {
            Mode::Hidden => {}
            Mode::Capsule => draw_capsule(ui, &pal, &full, &l),
            Mode::List => draw_list(ui, &pal, &full, &l, now),
        }
    });
}

fn draw_capsule(ui: &ui::UiState, pal: &Pal, full: &Rect, l: &ViewLayout) {
    let r = Rect::new(full.x, full.y, l.w, l.h);
    let radius = l.h / 2.0;
    let bg = if ui.capsule_hover {
        &pal.capsule_hover
    } else {
        &pal.capsule_bg
    };
    fill_rounded(r, radius, bg);
    stroke_rounded(
        Rect::new(r.x + 0.5, r.y + 0.5, r.w - 1.0, r.h - 1.0),
        radius - 0.5,
        1.0,
        &pal.capsule_stroke,
    );
    // 左侧一个 accent 小圆点（跟随系统强调色），后面是文案
    let dot_size = 5.0;
    let dot = Rect::new(
        r.x + 12.0,
        r.y + r.h / 2.0 - dot_size / 2.0,
        dot_size,
        dot_size,
    );
    fill_rounded(dot, dot_size / 2.0, &pal.accent);
    let font = unsafe { NSFont::systemFontOfSize_weight(10.5, NSFontWeightSemibold) };
    let text = "最近文件夹";
    draw_text_at(
        text,
        r.x + 22.0,
        r.y + (r.h - 15.0) / 2.0,
        &font,
        &pal.capsule_fg,
    );
}

fn draw_list(ui: &mut ui::UiState, pal: &Pal, full: &Rect, l: &ViewLayout, now: Instant) {
    let ox = full.x;
    let oy = full.y;
    let w = l.w;
    let h = l.h;

    // ---- 面板薄底色 + 细描边 ----
    fill_rounded(Rect::new(ox, oy, w, h), PANEL_RADIUS, &pal.tint);
    stroke_rounded(
        Rect::new(ox + 0.5, oy + 0.5, w - 1.0, h - 1.0),
        PANEL_RADIUS - 0.5,
        1.0,
        &pal.outline,
    );

    // ---- 头部 ----
    let title_font = unsafe { NSFont::systemFontOfSize_weight(11.5, NSFontWeightSemibold) };
    draw_text_at("最近文件夹", ox + 12.0, oy + 6.0, &title_font, &pal.title);

    let stat_font = unsafe { NSFont::systemFontOfSize_weight(10.0, NSFontWeightRegular) };
    let shown = ui.items.len();
    let stat = if ui.offline > 0 {
        format!("{}/{} · {} 离线", shown, ui.total_pool, ui.offline)
    } else {
        format!("{}/{}", shown, ui.total_pool)
    };
    draw_text_right(&stat, ox + w - 12.0, oy + 7.5, &stat_font, &pal.sub);

    // 分隔线
    fill_rect(Rect::new(ox, oy + HEADER_H - 1.0, w, 1.0), &pal.sep);

    // ---- 权限条 ----
    if l.banner {
        let by = oy + HEADER_H;
        let warn_bg =
            NSColor::systemOrangeColor().colorWithAlphaComponent(if ui.dark { 0.20 } else { 0.15 });
        fill_rect(Rect::new(ox, by, w, BANNER_H), &warn_bg);
        let bf = unsafe { NSFont::systemFontOfSize_weight(10.5, NSFontWeightMedium) };
        draw_text_at(
            "未授权控制权限 · 点击打开系统与 App 保护覆盖",
            ox + 12.0,
            by + 5.0,
            &bf,
            &pal.name,
        );
    }

    // ---- 内容区（可滚动，裁剪）----
    let content_rect = Rect::new(ox, oy + l.content_top, w, l.content_view_h);
    NSGraphicsContext::saveGraphicsState_class();
    let clip_nr = NSRect::new(
        NSPoint::new(content_rect.x, content_rect.y),
        NSSize::new(content_rect.w, content_rect.h),
    );
    NSBezierPath::bezierPathWithRect(clip_nr).addClip();

    if ui.items.is_empty() {
        let f1 = unsafe { NSFont::systemFontOfSize_weight(12.0, NSFontWeightMedium) };
        let f2 = unsafe { NSFont::systemFontOfSize_weight(10.5, NSFontWeightRegular) };
        draw_text_centered(
            "还没有可用的最近文件夹",
            ox + w / 2.0,
            oy + l.content_top + 14.0,
            &f1,
            &pal.name,
        );
        draw_text_centered(
            "用 Finder 或对话框（⇧⌘G）去过几个目录再试",
            ox + w / 2.0,
            oy + l.content_top + 34.0,
            &f2,
            &pal.sub,
        );
    }

    let scroll = ui.scroll;
    let name_font = unsafe { NSFont::systemFontOfSize_weight(12.5, NSFontWeightSemibold) };
    let path_font = unsafe { NSFont::systemFontOfSize_weight(11.0, NSFontWeightRegular) };
    let sec_font = unsafe { NSFont::systemFontOfSize_weight(10.0, NSFontWeightMedium) };

    // 段头
    for sec in &l.layout.sections {
        let sy = oy + l.content_top + sec.y - scroll;
        if sy + sec.h < content_rect.y || sy > content_rect.y + content_rect.h {
            continue;
        }
        draw_text_at(sec.label, ox + 12.0, sy + 2.5, &sec_font, &pal.section);
    }

    // 行
    for row in &l.layout.rows {
        let ry = oy + l.content_top + row.y - scroll;
        if ry + row.h < content_rect.y || ry > content_rect.y + content_rect.h {
            continue;
        }
        let Some(item) = ui.items.get(row.index) else {
            continue;
        };
        let is_hover = ui.hover == Some(row.index);
        let is_selected = ui.keyboard && ui.selected == Some(row.index);
        let band = Rect::new(ox + 4.0, ry + 1.0, w - 8.0, ROW_H - 2.0);
        if is_selected {
            fill_rounded(band, 6.0, &pal.selected);
        } else if is_hover {
            fill_rounded(band, 6.0, &pal.hover);
        } else if row.index % 2 == 1 {
            // 隔行深浅：轻微 zebra，读长列表不串行
            fill_rounded(band, 6.0, &pal.zebra);
        }
        if item.pinned {
            fill_rounded(Rect::new(ox + 5.0, ry + 10.0, 3.0, 18.0), 1.5, &pal.accent);
        }

        // 图标（系统通用文件夹符号，零触盘、零 TCC 弹窗）
        if let Some(icon) = icon_for(&item.path) {
            let dst = NSRect::new(NSPoint::new(ox + 14.0, ry + 10.0), NSSize::new(18.0, 18.0));
            let src = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
            icon.drawInRect_fromRect_operation_fraction(
                dst,
                src,
                NSCompositingOperation::SourceOver,
                1.0,
            );
        }

        // 名称（尾截）与路径（中间省略，保留两头）
        let avail = w - 38.0 - 10.0;
        let name = crate::text::truncate_tail(&item.name, avail as f32, &|s| {
            measure(s, &name_font) as f32
        });
        draw_text_at(&name, ox + 38.0, ry + 4.0, &name_font, &pal.name);

        let sub = crate::text::ellipsize_middle(&item.path, avail as f32, &|s| {
            measure(s, &path_font) as f32
        });
        draw_text_at(&sub, ox + 38.0, ry + 21.0, &path_font, &pal.sub);
    }

    NSGraphicsContext::restoreGraphicsState_class();

    // ---- toast ----
    if l.toast {
        if let Some(t) = &ui.toast {
            if now < t.until {
                let ty = oy + h - TOAST_H;
                let bg = match t.kind {
                    ToastKind::Warn => NSColor::systemOrangeColor()
                        .colorWithAlphaComponent(if ui.dark { 0.24 } else { 0.18 }),
                    ToastKind::Info => {
                        pal.accent
                            .colorWithAlphaComponent(if ui.dark { 0.24 } else { 0.16 })
                    }
                };
                fill_rounded(
                    Rect::new(ox + 6.0, ty + 2.0, w - 12.0, TOAST_H - 4.0),
                    5.0,
                    &bg,
                );
                let tf = unsafe { NSFont::systemFontOfSize_weight(10.5, NSFontWeightMedium) };
                let text = crate::text::truncate_tail(&t.text, (w - 28.0) as f32, &|s| {
                    measure(s, &tf) as f32
                });
                draw_text_at(&text, ox + 14.0, ty + 5.0, &tf, &pal.name);
            }
        }
    }

    let _ = SEC_H;
}
