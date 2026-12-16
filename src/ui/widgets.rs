// 可复用原生 egui 组件：徽章、区块卡片、积分进度条、折线/柱状 Painter 图表、模态弹窗、侧边抽屉
use crate::ui::theme::ThemePalette;
use egui::{Align2, Color32, CornerRadius, Frame, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2};

pub fn badge_pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    let bg = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 28);
    let border = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 95);
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.5).color(color));
        });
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
        .inner_margin(Margin::same(14))
        .show(ui, add_contents)
}

pub fn stat_tile(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    title: &str,
    value: &str,
    subtitle: &str,
    accent: Color32,
) {
    section_card(ui, palette, |ui| {
        ui.set_min_height(78.0);
        ui.label(RichText::new(title).size(12.5).color(palette.text_muted));
        ui.add_space(4.0);
        ui.label(RichText::new(value).size(24.0).strong().color(accent));
        if !subtitle.is_empty() {
            ui.add_space(2.0);
            ui.label(RichText::new(subtitle).size(11.5).color(palette.text_muted));
        }
    });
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
    painter.rect_filled(rect, CornerRadius::same((height * 0.5) as u8), palette.bar_off);
    if pct > 0.0 {
        let fill_w = (rect.width() * pct).max(height.min(rect.width()));
        let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
        painter.rect_filled(
            fill_rect,
            CornerRadius::same((height * 0.5) as u8),
            fill_color,
        );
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
            Color32::TRANSPARENT,
            Stroke::new(1.0, palette.border),
            palette.text_primary,
        )
    };
    ui.add(
        egui::Button::new(RichText::new(label).size(12.0).color(text_color))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(14)),
    )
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
        .anchor(Align2::RIGHT_TOP, Vec2::new(-8.0, 12.0))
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

/// 使用 egui::Painter 绘制带悬浮十字线和提示的趋势折线图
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

    painter.rect_filled(rect, CornerRadius::same(8), palette.bg_block);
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

    let pad_l = 44.0;
    let pad_r = 16.0;
    let pad_t = 16.0;
    let pad_b = 24.0;
    let plot = Rect::from_min_max(
        Pos2::new(rect.min.x + pad_l, rect.min.y + pad_t),
        Pos2::new((rect.max.x - pad_r).max(rect.min.x + pad_l + 20.0), (rect.max.y - pad_b).max(rect.min.y + pad_t + 20.0)),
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
            Stroke::new(1.0, palette.border),
        );
        let val = min_v + (max_v - min_v) * (t as f64);
        painter.text(
            Pos2::new(plot.min.x - 6.0, y),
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
            let tx = if n <= 1 { 0.5 } else { i as f32 / (n - 1) as f32 };
            let ty = ((p.value - min_v) / (max_v - min_v)).clamp(0.0, 1.0) as f32;
            Pos2::new(
                egui::lerp(plot.min.x..=plot.max.x, tx),
                egui::lerp(plot.max.y..=plot.min.y, ty),
            )
        })
        .collect();

    if coords.len() >= 2 {
        painter.add(egui::Shape::line(coords.clone(), Stroke::new(2.0, accent)));
    }
    for pos in &coords {
        painter.circle_filled(*pos, 3.0, accent);
    }

    // 首尾 X 轴标签
    if let (Some(first), Some(last)) = (points.first(), points.last()) {
        painter.text(
            Pos2::new(plot.min.x, plot.max.y + 4.0),
            Align2::LEFT_TOP,
            &first.label,
            egui::FontId::proportional(10.5),
            palette.text_muted,
        );
        if n > 1 {
            painter.text(
                Pos2::new(plot.max.x, plot.max.y + 4.0),
                Align2::RIGHT_TOP,
                &last.label,
                egui::FontId::proportional(10.5),
                palette.text_muted,
            );
        }
    }

    if let Some(hover) = response.hover_pos() {
        if let Some((idx, pos)) = coords
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                (a.x - hover.x)
                    .abs()
                    .partial_cmp(&(b.x - hover.x).abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        {
            painter.line_segment(
                [Pos2::new(pos.x, plot.min.y), Pos2::new(pos.x, plot.max.y)],
                Stroke::new(1.0, palette.text_muted),
            );
            painter.circle_stroke(*pos, 5.0, Stroke::new(1.5, accent));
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

/// 柱状分布图（用于 HomeView 套餐 / 额度分布等）
pub fn bar_chart(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    bars: &[(String, f64, Color32)],
    height: f32,
) {
    let w = ui.available_width().max(120.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(w, height), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(8), palette.bg_block);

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
    let pad_x = 16.0;
    let pad_t = 18.0;
    let pad_b = 26.0;
    let usable_w = (rect.width() - pad_x * 2.0).max(20.0);
    let usable_h = (rect.height() - pad_t - pad_b).max(20.0);
    let step = usable_w / (bars.len() as f32);
    let bar_w = (step * 0.56).clamp(8.0, 48.0);

    for (idx, (label, val, color)) in bars.iter().enumerate() {
        let cx = rect.min.x + pad_x + step * (idx as f32 + 0.5);
        let h_frac = (*val / max_v).clamp(0.0, 1.0) as f32;
        let bh = (usable_h * h_frac).max(if *val > 0.0 { 3.0 } else { 0.0 });
        let bar_rect = Rect::from_min_max(
            Pos2::new(cx - bar_w * 0.5, rect.max.y - pad_b - bh),
            Pos2::new(cx + bar_w * 0.5, rect.max.y - pad_b),
        );
        painter.rect_filled(bar_rect, CornerRadius::same(4), *color);
        painter.text(
            Pos2::new(cx, rect.max.y - pad_b + 6.0),
            Align2::CENTER_TOP,
            label,
            egui::FontId::proportional(11.0),
            palette.text_muted,
        );
        if *val > 0.0 {
            painter.text(
                Pos2::new(cx, bar_rect.min.y - 2.0),
                Align2::CENTER_BOTTOM,
                format!("{:.0}", val),
                egui::FontId::proportional(10.5),
                palette.text_primary,
            );
        }
        if let Some(hover) = response.hover_pos() {
            if hover.x >= bar_rect.min.x - 4.0 && hover.x <= bar_rect.max.x + 4.0 {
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
}
