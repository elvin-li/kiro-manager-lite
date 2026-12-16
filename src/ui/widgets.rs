// 可复用原生 egui 组件：状态胶囊、区块卡片、KPI 指标卡、进度条、平滑面积折线图、柱状图、遮罩弹窗、侧边抽屉
use crate::ui::icons::{icon_badge, paint_icon, Icon};
use crate::ui::theme::ThemePalette;
use egui::{
    pos2, vec2, Align2, Color32, CornerRadius, Frame, Margin, Mesh, Pos2, Rect, RichText, Sense,
    Shadow, Stroke, Vec2,
};

pub fn badge_pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    let bg = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 26);
    let border = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 75);
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(11))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).strong().color(color));
        });
}

pub fn status_dot_pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    let bg = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 24);
    let border = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 72);
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                let c = dot_rect.center();
                let halo = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 52);
                ui.painter().circle_filled(c, 5.0, halo);
                ui.painter().circle_filled(c, 3.0, color);
                ui.label(RichText::new(text).size(11.5).strong().color(color));
            });
        });
}

pub fn card_shadow(palette: &ThemePalette) -> Shadow {
    if palette.is_dark {
        Shadow::NONE
    } else {
        Shadow {
            offset: [0, 2],
            blur: 8,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(15, 23, 42, 10),
        }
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
        .corner_radius(CornerRadius::same(12))
        .shadow(card_shadow(palette))
        .inner_margin(Margin::same(16))
        .show(ui, add_contents)
}

pub fn section_header(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    icon: Icon,
    accent: Color32,
    title: &str,
    subtitle: &str,
) {
    ui.horizontal(|ui| {
        icon_badge(ui, icon, accent, 32.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(
                RichText::new(title)
                    .size(15.5)
                    .strong()
                    .color(palette.text_primary),
            );
            if !subtitle.is_empty() {
                ui.label(
                    RichText::new(subtitle)
                        .size(12.0)
                        .color(palette.text_muted),
                );
            }
        });
    });
}

pub fn primary_btn(label: &str, palette: &ThemePalette) -> egui::Button<'static> {
    egui::Button::new(RichText::new(label).strong().color(Color32::WHITE))
        .fill(palette.primary)
        .stroke(Stroke::new(1.0, palette.primary))
        .corner_radius(CornerRadius::same(8))
}

pub fn secondary_btn(label: &str, palette: &ThemePalette) -> egui::Button<'static> {
    let fill = if palette.is_dark {
        palette.bg_block
    } else {
        palette.bg_card
    };
    egui::Button::new(RichText::new(label).color(palette.text_primary))
        .fill(fill)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(8))
}

pub fn danger_btn(label: &str, palette: &ThemePalette) -> egui::Button<'static> {
    let bg = Color32::from_rgba_unmultiplied(palette.danger.r(), palette.danger.g(), palette.danger.b(), 26);
    let border = Color32::from_rgba_unmultiplied(palette.danger.r(), palette.danger.g(), palette.danger.b(), 95);
    egui::Button::new(RichText::new(label).strong().color(palette.danger))
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(8))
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
    let stroke_col = if hovered {
        palette.primary_border
    } else {
        palette.border
    };
    let fill_col = if hovered {
        palette.bg_card_hover
    } else {
        palette.bg_card
    };

    let inner = Frame::new()
        .fill(fill_col)
        .stroke(Stroke::new(1.0, stroke_col))
        .corner_radius(CornerRadius::same(12))
        .shadow(card_shadow(palette))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_min_height(74.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(12.5).color(palette.text_muted));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(ic) = icon {
                        icon_badge(ui, ic, accent, 24.0);
                    } else {
                        let (bar_r, _) = ui.allocate_exact_size(vec2(18.0, 4.0), Sense::hover());
                        ui.painter().rect_filled(bar_r, CornerRadius::same(2), accent);
                    }
                });
            });
            ui.add_space(6.0);
            ui.label(RichText::new(value).size(26.0).strong().color(accent));
            if !subtitle.is_empty() {
                ui.add_space(3.0);
                ui.label(RichText::new(subtitle).size(11.5).color(palette.text_muted));
            }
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
        if height >= 6.0 && fill_w >= 8.0 {
            let gloss = Rect::from_min_size(
                pos2(fill_rect.min.x + 2.0, fill_rect.min.y + 1.0),
                vec2((fill_rect.width() - 4.0).max(2.0), 1.5),
            );
            painter.rect_filled(
                gloss,
                CornerRadius::same(1),
                Color32::from_rgba_unmultiplied(255, 255, 255, 48),
            );
        }
    }
}

pub fn chip_toggle(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    selected: bool,
) -> egui::Response {
    let (fill, stroke, text_color) = if selected {
        (
            palette.primary,
            Stroke::new(1.0, palette.primary),
            Color32::WHITE,
        )
    } else {
        (
            if palette.is_dark {
                palette.bg_block
            } else {
                palette.bg_card
            },
            Stroke::new(1.0, palette.border),
            palette.text_secondary,
        )
    };
    let resp = ui.add(
        egui::Button::new(RichText::new(label).size(12.0).color(text_color))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(14)),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn paint_modal_backdrop(ctx: &egui::Context, id_source: &str) {
    let is_dark = ctx.theme() == egui::Theme::Dark;
    let alpha = if is_dark { 110 } else { 52 };
    let rect = ctx.content_rect();
    egui::Area::new(egui::Id::NULL.with(("modal_backdrop", id_source)))
        .order(egui::Order::Middle)
        .fixed_pos(rect.min)
        .interactable(false)
        .show(ctx, |ui| {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, Color32::from_black_alpha(alpha));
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
    egui::Window::new(title)
        .id(egui::Id::NULL.with(id_source))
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
    egui::Window::new(title)
        .id(egui::Id::NULL.with(id_source))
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

/// 使用 egui::Painter 绘制带垂直渐变填充、参考网格线、外环数据点及悬浮十字线的趋势折线图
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
        CornerRadius::same(10),
        palette.bg_code,
        Stroke::new(1.0, palette.border_subtle),
        egui::StrokeKind::Inside,
    );
    if points.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "暂无历史记录",
            egui::FontId::proportional(13.0),
            palette.text_muted,
        );
        return;
    }

    let pad_l = 46.0;
    let pad_r = 18.0;
    let pad_t = 18.0;
    let pad_b = 26.0;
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

    // 水平参考线
    for i in 0..=3 {
        let t = i as f32 / 3.0;
        let y = egui::lerp(plot.max.y..=plot.min.y, t);
        painter.line_segment(
            [Pos2::new(plot.min.x, y), Pos2::new(plot.max.x, y)],
            Stroke::new(1.0, palette.border_subtle),
        );
        let val = min_v + (max_v - min_v) * (t as f64);
        painter.text(
            Pos2::new(plot.min.x - 8.0, y),
            Align2::RIGHT_CENTER,
            format!("{val:.0}"),
            egui::FontId::proportional(10.5),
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
        // 垂直渐变面积填充
        let top_col = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 46);
        let bot_col = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 0);
        let mut mesh = Mesh::default();
        for win in coords.windows(2) {
            let p0 = win[0];
            let p1 = win[1];
            let b0 = Pos2::new(p0.x, plot.max.y);
            let b1 = Pos2::new(p1.x, plot.max.y);
            let base = mesh.vertices.len() as u32;
            mesh.colored_vertex(p0, top_col);
            mesh.colored_vertex(p1, top_col);
            mesh.colored_vertex(b1, bot_col);
            mesh.colored_vertex(b0, bot_col);
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base, base + 2, base + 3);
        }
        painter.add(egui::Shape::mesh(mesh));
        painter.add(egui::Shape::line(coords.clone(), Stroke::new(2.2, accent)));
    }

    for pos in &coords {
        painter.circle_filled(*pos, 3.6, accent);
        painter.circle_filled(*pos, 1.6, palette.bg_card);
    }

    // 首尾 X 轴标签
    if let (Some(first), Some(last)) = (points.first(), points.last()) {
        painter.text(
            Pos2::new(plot.min.x, plot.max.y + 5.0),
            Align2::LEFT_TOP,
            &first.label,
            egui::FontId::proportional(10.5),
            palette.text_muted,
        );
        if n > 1 {
            painter.text(
                Pos2::new(plot.max.x, plot.max.y + 5.0),
                Align2::RIGHT_TOP,
                &last.label,
                egui::FontId::proportional(10.5),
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
            painter.line_segment(
                [Pos2::new(pos.x, plot.min.y), Pos2::new(pos.x, plot.max.y)],
                Stroke::new(1.0, palette.primary_border),
            );
            painter.circle_filled(*pos, 5.5, accent);
            painter.circle_filled(*pos, 2.5, Color32::WHITE);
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

/// 柱状分布图（带背景凹槽轨道、顶圆角柱条与悬浮提示）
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
        CornerRadius::same(10),
        palette.bg_code,
        Stroke::new(1.0, palette.border_subtle),
        egui::StrokeKind::Inside,
    );

    if bars.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "暂无数据",
            egui::FontId::proportional(13.0),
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
    let pad_b = 28.0;
    let usable_w = (rect.width() - pad_x * 2.0).max(20.0);
    let usable_h = (rect.height() - pad_t - pad_b).max(20.0);
    let step = usable_w / (bars.len() as f32);
    let bar_w = (step * 0.54).clamp(10.0, 46.0);
    let bar_top_radius = CornerRadius {
        nw: 6,
        ne: 6,
        sw: 1,
        se: 1,
    };

    for (idx, (label, val, color)) in bars.iter().enumerate() {
        let cx = rect.min.x + pad_x + step * (idx as f32 + 0.5);
        let track_rect = Rect::from_min_max(
            Pos2::new(cx - bar_w * 0.5, rect.min.y + pad_t),
            Pos2::new(cx + bar_w * 0.5, rect.max.y - pad_b),
        );
        painter.rect_filled(track_rect, CornerRadius::same(6), palette.bar_off);

        let h_frac = (*val / max_v).clamp(0.0, 1.0) as f32;
        let bh = (usable_h * h_frac).max(if *val > 0.0 { 4.0 } else { 0.0 });
        let bar_rect = Rect::from_min_max(
            Pos2::new(cx - bar_w * 0.5, rect.max.y - pad_b - bh),
            Pos2::new(cx + bar_w * 0.5, rect.max.y - pad_b),
        );
        let is_hovered = response
            .hover_pos()
            .is_some_and(|h| h.x >= bar_rect.min.x - 4.0 && h.x <= bar_rect.max.x + 4.0);
        if bh > 0.0 {
            let draw_col = if is_hovered {
                Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 230)
            } else {
                *color
            };
            painter.rect_filled(bar_rect, bar_top_radius, draw_col);
        }
        painter.text(
            Pos2::new(cx, rect.max.y - pad_b + 7.0),
            Align2::CENTER_TOP,
            label,
            egui::FontId::proportional(11.0),
            palette.text_muted,
        );
        if *val > 0.0 {
            painter.text(
                Pos2::new(cx, bar_rect.min.y - 3.0),
                Align2::CENTER_BOTTOM,
                format!("{:.0}", val),
                egui::FontId::proportional(10.5),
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

/// 仅供内部快速绘制矢量图标的小辅助
#[allow(dead_code)]
pub fn inline_icon_label(ui: &mut egui::Ui, icon: Icon, text: &str, color: Color32) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        let (r, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
        paint_icon(ui.painter(), r, icon, color);
        ui.label(RichText::new(text).color(color));
    });
}
