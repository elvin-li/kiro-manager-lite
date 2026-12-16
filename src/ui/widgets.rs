// Ant Design v4 风格可复用原生 egui 组件
use crate::ui::icons::{paint_icon, Icon};
pub use crate::ui::theme::TagColor;
use crate::ui::theme::ThemePalette;
use egui::{
    pos2, vec2, Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, Mesh, Pos2,
    Rect, RichText, Sense, Shadow, Shape, Stroke, Vec2,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtnKind {
    Primary,
    Default,
    Dashed,
    Text,
    Link,
    Danger,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtnSize {
    Small,
    Middle,
    Large,
}

/// 生成使用真实 Bold 字体族的 RichText（对应 CSS `font-weight >= 500`）
pub fn strong(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(FontId::new(size, FontFamily::Name("bold".into())))
}

fn nearest_tag_color(palette: &ThemePalette, color: Color32) -> TagColor {
    if color == palette.success {
        return TagColor::Success;
    }
    if color == palette.danger {
        return TagColor::Error;
    }
    if color == palette.warning {
        return TagColor::Warning;
    }
    if color == palette.info {
        return TagColor::Processing;
    }
    if color == palette.primary {
        return TagColor::Purple;
    }
    let (r, g, b) = (color.r() as i16, color.g() as i16, color.b() as i16);
    if g > r + 35 && g >= b {
        TagColor::Success
    } else if r > g + 50 && r > b + 50 {
        TagColor::Error
    } else if r > 170 && g > 70 && g < 155 && b < 80 {
        TagColor::Orange
    } else if r > 160 && g >= 130 && b < 90 {
        TagColor::Warning
    } else if b > r + 40 && b >= g {
        TagColor::Processing
    } else if r > 80 && b > 140 && g < 120 {
        TagColor::Purple
    } else if g > 130 && b > 130 && r < 90 {
        TagColor::Cyan
    } else {
        TagColor::Default
    }
}

pub fn ant_tag(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    text: &str,
    color: TagColor,
) -> egui::Response {
    let (bg, border, fg) = p.tag(color);
    let font = FontId::proportional(12.0);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, fg);
    let w = (galley.size().x + 14.0).max(20.0);
    let h = 22.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(6),
            bg,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        let text_pos = pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(text_pos, galley, fg);
    }
    resp
}

pub fn ant_tag_borderless(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    text: &str,
    color: TagColor,
) -> egui::Response {
    let (bg, fg) = if color == TagColor::Default {
        (p.bg_code, p.text_primary)
    } else {
        let (b, _, f) = p.tag(color);
        (b, f)
    };
    let font = FontId::proportional(12.0);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, fg);
    let w = (galley.size().x + 14.0).max(20.0);
    let h = 20.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(4), bg);
        let text_pos = pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(text_pos, galley, fg);
    }
    resp
}

pub fn ant_button(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    label: &str,
    kind: BtnKind,
    size: BtnSize,
    icon: Option<Icon>,
) -> egui::Response {
    let (height, pad_x, font_sz, radius) = match size {
        BtnSize::Small => (24.0, 7.0, 12.5, 6),
        BtnSize::Middle => (32.0, 15.0, 14.0, 8),
        BtnSize::Large => (40.0, 15.0, 15.5, 8),
    };
    let icon_sz = match size {
        BtnSize::Small => 12.0,
        BtnSize::Middle => 14.0,
        BtnSize::Large => 15.0,
    };
    let gap = if icon.is_some() && !label.is_empty() {
        6.0
    } else {
        0.0
    };
    let font = FontId::proportional(font_sz);
    let measure = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), p.text_primary);
    let content_w = if icon.is_some() {
        icon_sz + gap + measure.size().x
    } else {
        measure.size().x
    };
    let w = if label.is_empty() && icon.is_some() {
        height
    } else {
        (pad_x * 2.0 + content_w).max(height)
    };

    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        let active = resp.is_pointer_button_down_on();
        let (fill, stroke_col, fg) = match kind {
            BtnKind::Primary => {
                let c = if active || hovered {
                    p.primary_hover
                } else {
                    p.primary
                };
                (c, Some(c), Color32::WHITE)
            }
            BtnKind::Default | BtnKind::Dashed => {
                let border = if active {
                    p.primary
                } else if hovered {
                    p.primary_hover
                } else {
                    p.border_control
                };
                let text = if active {
                    p.primary
                } else if hovered {
                    p.primary_hover
                } else {
                    p.text_primary
                };
                (p.bg_card, Some(border), text)
            }
            BtnKind::Text => (
                if hovered {
                    p.fill_hover
                } else {
                    Color32::TRANSPARENT
                },
                None,
                p.text_primary,
            ),
            BtnKind::Link => (
                Color32::TRANSPARENT,
                None,
                if hovered { p.primary_hover } else { p.primary },
            ),
            BtnKind::Danger => {
                let bg = if hovered {
                    Color32::from_rgba_unmultiplied(p.danger.r(), p.danger.g(), p.danger.b(), 14)
                } else {
                    p.bg_card
                };
                (bg, Some(p.danger), p.danger)
            }
        };

        let painter = ui.painter();
        if kind == BtnKind::Dashed {
            painter.rect_filled(rect, CornerRadius::same(radius), fill);
            if let Some(sc) = stroke_col {
                let r_inner = rect.shrink(0.5);
                let stroke = Stroke::new(1.0, sc);
                let segs = [
                    [r_inner.left_top(), r_inner.right_top()],
                    [r_inner.right_top(), r_inner.right_bottom()],
                    [r_inner.right_bottom(), r_inner.left_bottom()],
                    [r_inner.left_bottom(), r_inner.left_top()],
                ];
                for s in segs {
                    painter.add(Shape::dashed_line(&s, stroke, 4.0, 3.0));
                }
            }
        } else {
            let stroke = stroke_col.map_or(Stroke::NONE, |sc| Stroke::new(1.0, sc));
            painter.rect(
                rect,
                CornerRadius::same(radius),
                fill,
                stroke,
                egui::StrokeKind::Inside,
            );
        }

        let start_x = rect.center().x - content_w * 0.5;
        let mut cur_x = start_x;
        if let Some(ic) = icon {
            let ir = Rect::from_min_size(
                pos2(cur_x, rect.center().y - icon_sz * 0.5),
                Vec2::splat(icon_sz),
            );
            paint_icon(painter, ir, ic, fg);
            cur_x += icon_sz + gap;
        }
        if !label.is_empty() {
            let galley = painter.layout_no_wrap(label.to_string(), font, fg);
            painter.galley(
                pos2(cur_x, rect.center().y - galley.size().y * 0.5),
                galley,
                fg,
            );
        }
    }
    resp
}

pub fn ant_switch(ui: &mut egui::Ui, p: &ThemePalette, on: &mut bool) -> egui::Response {
    ant_switch_sized(ui, p, on, BtnSize::Middle)
}

pub fn ant_switch_sized(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    on: &mut bool,
    size: BtnSize,
) -> egui::Response {
    let (w, h) = match size {
        BtnSize::Small => (28.0, 16.0),
        _ => (44.0, 22.0),
    };
    let (rect, mut resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let track_col = if *on {
            if resp.hovered() {
                p.primary_hover
            } else {
                p.primary
            }
        } else {
            p.text_disabled
        };
        let radius = (h * 0.5).ceil() as u8;
        ui.painter()
            .rect_filled(rect, CornerRadius::same(radius), track_col);
        let pad = 2.0;
        let knob_r = (h - pad * 2.0) * 0.5;
        let cx = if *on {
            rect.max.x - pad - knob_r
        } else {
            rect.min.x + pad + knob_r
        };
        ui.painter()
            .circle_filled(pos2(cx, rect.center().y), knob_r, Color32::WHITE);
    }
    resp
}

pub fn badge_pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    let is_dark = ui.ctx().theme() == egui::Theme::Dark;
    let palette = crate::ui::theme::palette_for(is_dark, "#7c3aed");
    let tag_col = nearest_tag_color(&palette, color);
    let _ = ant_tag(ui, &palette, text, tag_col);
}

pub fn status_dot_pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    badge_pill(ui, text, color);
}

pub fn card_shadow(_palette: &ThemePalette) -> Shadow {
    Shadow::NONE
}

pub fn hover_shadow(palette: &ThemePalette) -> Shadow {
    Shadow {
        offset: [0, 2],
        blur: 8,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(0, 0, 0, if palette.is_dark { 89 } else { 15 }),
    }
}

pub fn section_card<R>(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    Frame::new()
        .fill(palette.bg_card)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(10))
        .shadow(Shadow::NONE)
        .inner_margin(Margin::same(16))
        .show(ui, add_contents)
}

pub fn section_header(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    icon: Icon,
    _accent: Color32,
    title: &str,
    subtitle: &str,
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (ir, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
        paint_icon(ui.painter(), ir, icon, palette.primary);
        ui.label(strong(title, 15.0).color(palette.text_primary));
        if !subtitle.is_empty() {
            ui.label(
                RichText::new(subtitle)
                    .size(12.0)
                    .color(palette.text_muted),
            );
        }
    });
}

pub fn primary_btn(label: &str, palette: &ThemePalette) -> egui::Button<'static> {
    egui::Button::new(RichText::new(label).size(14.0).color(Color32::WHITE))
        .fill(palette.primary)
        .stroke(Stroke::new(1.0, palette.primary))
        .corner_radius(CornerRadius::same(8))
        .min_size(vec2(0.0, 32.0))
}

pub fn secondary_btn(label: &str, palette: &ThemePalette) -> egui::Button<'static> {
    egui::Button::new(RichText::new(label).size(14.0).color(palette.text_primary))
        .fill(palette.bg_card)
        .stroke(Stroke::new(1.0, palette.border_control))
        .corner_radius(CornerRadius::same(8))
        .min_size(vec2(0.0, 32.0))
}

pub fn danger_btn(label: &str, palette: &ThemePalette) -> egui::Button<'static> {
    egui::Button::new(RichText::new(label).size(14.0).color(palette.danger))
        .fill(palette.bg_card)
        .stroke(Stroke::new(1.0, palette.danger))
        .corner_radius(CornerRadius::same(8))
        .min_size(vec2(0.0, 32.0))
}

pub fn stat_tile(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    title: &str,
    value: &str,
    subtitle: &str,
    accent: Color32,
) {
    let _ = stat_tile_impl(ui, palette, None, title, value, subtitle, accent, false);
}

pub fn stat_tile_clickable(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    icon: Icon,
    title: &str,
    value: &str,
    subtitle: &str,
    accent: Color32,
    clickable: bool,
) -> bool {
    stat_tile_impl(ui, palette, Some(icon), title, value, subtitle, accent, clickable)
}

#[allow(clippy::too_many_arguments)]
fn stat_tile_impl(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    icon: Option<Icon>,
    title: &str,
    value: &str,
    subtitle: &str,
    accent: Color32,
    clickable: bool,
) -> bool {
    let id = ui.make_persistent_id(("stat_tile", title, value));
    let hovered = clickable && ui.ctx().read_response(id).is_some_and(|r| r.hovered());
    let shadow = if hovered {
        hover_shadow(palette)
    } else {
        Shadow::NONE
    };

    let inner = Frame::new()
        .fill(palette.bg_card)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(10))
        .shadow(shadow)
        .inner_margin(Margin::symmetric(16, 14))
        .show(ui, |ui| {
            ui.set_min_height(64.0);
            ui.horizontal(|ui| {
                if let Some(ic) = icon {
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                    paint_icon(ui.painter(), ir, ic, accent);
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(strong(value, 22.0).color(palette.text_primary));
                    let sub_lbl = if !subtitle.is_empty() && title != subtitle {
                        format!("{title} · {subtitle}")
                    } else {
                        title.to_string()
                    };
                    ui.label(RichText::new(sub_lbl).size(12.0).color(palette.text_muted));
                });
            });
        });

    if !clickable {
        return false;
    }
    let resp = ui.interact(inner.response.rect, id, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

pub fn quota_bar(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    current: f64,
    limit: f64,
    height: f32,
) {
    let pct = if limit > 0.0 {
        (current / limit).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let fill_color = if pct >= 0.9 {
        palette.danger
    } else if pct >= 0.7 {
        palette.warning
    } else {
        palette.success
    };

    let avail_w = ui.available_width().max(40.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, height), Sense::hover());
    let painter = ui.painter();
    let radius = CornerRadius::same((height * 0.5).ceil() as u8);
    painter.rect_filled(rect, radius, palette.bar_off);
    if pct > 0.0 {
        let fill_w = (rect.width() * pct).max(height.min(rect.width()));
        let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
        painter.rect_filled(fill_rect, radius, fill_color);
    }
}

pub fn chip_toggle(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    selected: bool,
) -> egui::Response {
    let font = FontId::proportional(12.0);
    let fg = if selected {
        Color32::WHITE
    } else {
        palette.text_primary
    };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
    let w = (galley.size().x + 18.0).max(32.0);
    let h = 24.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let (fill, border) = if selected {
            (palette.primary, palette.primary)
        } else if resp.hovered() {
            (Color32::TRANSPARENT, palette.primary)
        } else {
            (Color32::TRANSPARENT, palette.border)
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(12),
            fill,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        ui.painter().galley(
            pos2(
                rect.center().x - galley.size().x * 0.5,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            fg,
        );
    }
    resp
}

fn paint_modal_backdrop(ctx: &egui::Context, id_source: &str) {
    let rect = ctx.content_rect();
    egui::Area::new(egui::Id::NULL.with(("modal_backdrop", id_source)))
        .order(egui::Order::Middle)
        .fixed_pos(rect.min)
        .interactable(false)
        .show(ctx, |ui| {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, Color32::from_black_alpha(115));
        });
}

pub fn modal_window<R>(
    ctx: &egui::Context,
    id_source: &str,
    title: &str,
    width: f32,
    open: &mut bool,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> Option<R> {
    if !*open {
        return None;
    }
    paint_modal_backdrop(ctx, id_source);
    let mut out = None;
    let is_dark = ctx.theme() == egui::Theme::Dark;
    let frame = Frame::window(&ctx.style_of(if is_dark { egui::Theme::Dark } else { egui::Theme::Light }))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(24, 18));
    egui::Window::new(strong(title, 16.0))
        .id(egui::Id::NULL.with(id_source))
        .frame(frame)
        .open(open)
        .collapsible(false)
        .resizable(true)
        .default_width(width)
        .max_width(width.max(760.0))
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            out = Some(add_contents(ui));
        });
    out
}

pub fn side_drawer<R>(
    ctx: &egui::Context,
    id_source: &str,
    title: &str,
    width: f32,
    open: &mut bool,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> Option<R> {
    if !*open {
        return None;
    }
    paint_modal_backdrop(ctx, id_source);
    let screen_h = ctx.content_rect().height().max(400.0);
    let mut out = None;
    let is_dark = ctx.theme() == egui::Theme::Dark;
    let frame = Frame::window(&ctx.style_of(if is_dark { egui::Theme::Dark } else { egui::Theme::Light }))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(20, 16));
    egui::Window::new(strong(title, 16.0))
        .id(egui::Id::NULL.with(id_source))
        .frame(frame)
        .open(open)
        .collapsible(false)
        .resizable(true)
        .default_width(width)
        .min_width(340.0)
        .max_width(760.0)
        .default_height((screen_h - 32.0).max(360.0))
        .anchor(Align2::RIGHT_TOP, Vec2::new(-10.0, 12.0))
        .show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                out = Some(add_contents(ui));
            });
        });
    out
}

/// 折线图数据点（label, value, tooltip_detail）
pub struct LinePoint {
    pub label: String,
    pub value: f64,
    pub detail: String,
}

/// Ant 风格折线图：细 2px 折线、淡色 8% 面积填充、虚线网格与跟随十字虚线
pub fn line_chart(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    points: &[LinePoint],
    accent: Color32,
    height: f32,
) {
    let w = ui.available_width().max(120.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(w, height), Sense::hover());
    let painter = ui.painter_at(rect);

    painter.rect(
        rect,
        CornerRadius::same(8),
        palette.bg_card,
        Stroke::new(1.0, palette.border_secondary),
        egui::StrokeKind::Inside,
    );
    if points.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "暂无历史记录",
            FontId::proportional(13.0),
            palette.text_muted,
        );
        return;
    }

    let pad_l = 44.0;
    let pad_r = 16.0;
    let pad_t = 16.0;
    let pad_b = 24.0;
    let plot = Rect::from_min_max(
        Pos2::new(rect.min.x + pad_l, rect.min.y + pad_t),
        Pos2::new(
            (rect.max.x - pad_r).max(rect.min.x + pad_l + 20.0),
            (rect.max.y - pad_b).max(rect.min.y + pad_t + 20.0),
        ),
    );

    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    for p in points {
        if p.value.is_finite() {
            min_v = min_v.min(p.value);
            max_v = max_v.max(p.value);
        }
    }
    if !min_v.is_finite() || !max_v.is_finite() {
        min_v = 0.0;
        max_v = 1.0;
    }
    if (max_v - min_v).abs() < 1e-6 {
        min_v = (min_v - 1.0).max(0.0);
        max_v += 1.0;
    }

    for i in 0..=3 {
        let t = i as f32 / 3.0;
        let y = egui::lerp(plot.max.y..=plot.min.y, t);
        painter.line_segment(
            [Pos2::new(plot.min.x, y), Pos2::new(plot.max.x, y)],
            Stroke::new(1.0, palette.border_secondary),
        );
        let val = min_v + (max_v - min_v) * (t as f64);
        painter.text(
            Pos2::new(plot.min.x - 8.0, y),
            Align2::RIGHT_CENTER,
            format!("{val:.0}"),
            FontId::proportional(11.0),
            palette.text_muted,
        );
    }

    let n = points.len();
    let coords: Vec<Pos2> = points
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let tx = if n <= 1 {
                0.5
            } else {
                i as f32 / (n - 1) as f32
            };
            let ty = ((p.value - min_v) / (max_v - min_v)).clamp(0.0, 1.0) as f32;
            Pos2::new(
                egui::lerp(plot.min.x..=plot.max.x, tx),
                egui::lerp(plot.max.y..=plot.min.y, ty),
            )
        })
        .collect();

    if coords.len() >= 2 {
        let flat_fill = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 20);
        let mut mesh = Mesh::default();
        for win in coords.windows(2) {
            let p0 = win[0];
            let p1 = win[1];
            let b0 = Pos2::new(p0.x, plot.max.y);
            let b1 = Pos2::new(p1.x, plot.max.y);
            let base = mesh.vertices.len() as u32;
            mesh.colored_vertex(p0, flat_fill);
            mesh.colored_vertex(p1, flat_fill);
            mesh.colored_vertex(b1, flat_fill);
            mesh.colored_vertex(b0, flat_fill);
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base, base + 2, base + 3);
        }
        painter.add(Shape::mesh(mesh));
        painter.add(Shape::line(coords.clone(), Stroke::new(2.0, accent)));
    }

    for pos in &coords {
        painter.circle_filled(*pos, 3.0, accent);
        painter.circle_filled(*pos, 1.5, palette.bg_card);
    }

    if let (Some(first), Some(last)) = (points.first(), points.last()) {
        painter.text(
            Pos2::new(plot.min.x, plot.max.y + 5.0),
            Align2::LEFT_TOP,
            &first.label,
            FontId::proportional(11.0),
            palette.text_muted,
        );
        if n > 1 {
            painter.text(
                Pos2::new(plot.max.x, plot.max.y + 5.0),
                Align2::RIGHT_TOP,
                &last.label,
                FontId::proportional(11.0),
                palette.text_muted,
            );
        }
    }

    if let Some(hover) = response.hover_pos() {
        if let Some((idx, pos)) = coords.iter().enumerate().min_by(|(_, a), (_, b)| {
            (a.x - hover.x)
                .abs()
                .partial_cmp(&(b.x - hover.x).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        }) {
            painter.add(Shape::dashed_line(
                &[Pos2::new(pos.x, plot.min.y), Pos2::new(pos.x, plot.max.y)],
                Stroke::new(1.0, palette.text_muted),
                3.0,
                3.0,
            ));
            painter.circle_filled(*pos, 4.5, accent);
            painter.circle_filled(*pos, 2.0, palette.bg_card);
            let detail = &points[idx].detail;
            egui::Tooltip::always_open(
                ui.ctx().clone(),
                ui.layer_id(),
                response.id.with("line_tip"),
                rect,
            )
            .show(|ui| {
                ui.label(detail);
            });
        }
    }
}

/// 简洁柱状 distribution 图
pub fn bar_chart(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    bars: &[(String, f64, Color32)],
    height: f32,
) {
    let w = ui.available_width().max(120.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(w, height), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect(
        rect,
        CornerRadius::same(8),
        palette.bg_card,
        Stroke::new(1.0, palette.border_secondary),
        egui::StrokeKind::Inside,
    );

    if bars.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "暂无数据",
            FontId::proportional(13.0),
            palette.text_muted,
        );
        return;
    }

    let max_v = bars
        .iter()
        .map(|(_, v, _)| *v)
        .fold(0.0_f64, f64::max)
        .max(1.0);
    let pad_x = 18.0;
    let pad_t = 22.0;
    let pad_b = 26.0;
    let usable_w = (rect.width() - pad_x * 2.0).max(20.0);
    let usable_h = (rect.height() - pad_t - pad_b).max(20.0);
    let step = usable_w / (bars.len() as f32);
    let bar_w = (step * 0.5).clamp(10.0, 44.0);
    let bar_top_radius = CornerRadius {
        nw: 4,
        ne: 4,
        sw: 0,
        se: 0,
    };

    for (idx, (label, val, color)) in bars.iter().enumerate() {
        let cx = rect.min.x + pad_x + step * (idx as f32 + 0.5);
        let h_frac = (*val / max_v).clamp(0.0, 1.0) as f32;
        let bh = (usable_h * h_frac).max(if *val > 0.0 { 3.0 } else { 0.0 });
        let bar_rect = Rect::from_min_max(
            Pos2::new(cx - bar_w * 0.5, rect.max.y - pad_b - bh),
            Pos2::new(cx + bar_w * 0.5, rect.max.y - pad_b),
        );
        let is_hovered = response
            .hover_pos()
            .is_some_and(|h| h.x >= bar_rect.min.x - 4.0 && h.x <= bar_rect.max.x + 4.0);
        if bh > 0.0 {
            let draw_col = if is_hovered {
                Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 220)
            } else {
                *color
            };
            painter.rect_filled(bar_rect, bar_top_radius, draw_col);
        }
        painter.text(
            Pos2::new(cx, rect.max.y - pad_b + 7.0),
            Align2::CENTER_TOP,
            label,
            FontId::proportional(11.0),
            palette.text_muted,
        );
        if *val > 0.0 {
            painter.text(
                Pos2::new(cx, bar_rect.min.y - 3.0),
                Align2::CENTER_BOTTOM,
                format!("{:.0}", val),
                FontId::proportional(11.0),
                palette.text_primary,
            );
        }
        if is_hovered {
            egui::Tooltip::always_open(
                ui.ctx().clone(),
                ui.layer_id(),
                response.id.with(("bar_tip", idx)),
                bar_rect,
            )
            .show(|ui| {
                ui.label(format!("{label}: {val:.0}"));
            });
        }
    }
}

#[allow(dead_code)]
pub fn inline_icon_label(ui: &mut egui::Ui, icon: Icon, text: &str, color: Color32) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        let (r, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
        paint_icon(ui.painter(), r, icon, color);
        ui.label(RichText::new(text).color(color));
    });
}
