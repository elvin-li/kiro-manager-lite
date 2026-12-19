// API Key 管理模态弹窗集合：添加、导入、导出、在线测活、批量测活、批量模型、批量备注、分组管理/选择、积分历史、网关历史、Kiro CLI 连接
use crate::accounts::usage_history::{clear_usage_history, get_usage_history};
use crate::events::{emit, repaint, toast, AppEvent};
use crate::export::{export_to_file, export_to_xlsx};
use crate::gateway::scheduler::mark_manual_full_sync;
use crate::gateway::{
    add_key, get_points, list_key_model_details, list_key_models, load_keys,
    record_chat_test_result, reset_gateway_stats, set_key_groups, set_keys_group, set_keys_note,
    sync_key,
};
use crate::i18n::tr;
use crate::kiro::chat::stream_api_key_chat;
use crate::kiro::cli_env::{kiro_cli_env_status, remove_kiro_cli_env, write_kiro_cli_env};
use crate::runtime::spawn;
use crate::store::{get_key_data_arc, get_settings, set_settings};
use crate::types::{
    build_model_request_fields, group_ids_of_key, is_key_trashed, AccountGroup, ChatRawAttempt,
    ChatRawTrace, ChatTestChunk, ChatTestResult, GatewayCallPoint, KeyEntry, KeyGatewayData,
    KeyModelInfo, KiroCliEnvStatus, UsageHistoryEntry, XlsxColumn, XlsxSheet, DEFAULT_REGION,
};
use crate::ui::helpers::{
    copy_to_clipboard, display_email, display_key, display_note, endpoint_name, format_credits,
    format_credits_pair, format_full_datetime, usage_color,
};
use crate::ui::icons::{paint_icon, Icon};
use crate::ui::theme::{TagColor, ThemePalette};
use crate::ui::transfer::{
    api_key_export_filename, build_api_key_export_content, export_stamp, safe_name_part,
};
use crate::ui::views::context::{KeyModalRequest, UiShared};
use crate::ui::widgets::{
    ant_button, ant_tag, bar_chart, chip_toggle, line_chart, modal_window, section_card,
    stat_tile, strong, BtnKind, BtnSize, LinePoint,
};
use crate::utils::now_ms;
use egui::{
    pos2, vec2, Color32, CornerRadius, FontId, Frame, Margin, Pos2, Rect, RichText, Sense, Shape,
    Stroke, Vec2,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// 共享并发数步进器（1..=20，默认 3），实时持久化至 `AppSettings::batch_concurrency`
fn batch_concurrency_stepper(ui: &mut egui::Ui, p: &ThemePalette, disabled: bool) -> usize {
    let stored = get_settings().batch_concurrency.clamp(1, 20) as u32;
    let mut val = stored;
    let mut next_val: Option<u32> = None;

    ui.add_enabled_ui(!disabled, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(
                RichText::new(tr("components.batchConcurrency", "并发"))
                    .size(12.0)
                    .color(p.text_muted),
            );
            if ant_button(ui, p, "−", BtnKind::Default, BtnSize::Small, None)
                .on_hover_text("1..20")
                .clicked()
                && val > 1
            {
                next_val = Some(val - 1);
            }
            let dv = ui.add_sized(
                Vec2::new(40.0, 22.0),
                egui::DragValue::new(&mut val).range(1..=20).speed(0.1),
            );
            if dv.changed() || dv.lost_focus() {
                let clamped = val.clamp(1, 20);
                if clamped != stored {
                    next_val = Some(clamped);
                }
            }
            if ant_button(ui, p, "+", BtnKind::Default, BtnSize::Small, None)
                .on_hover_text("1..20")
                .clicked()
                && val < 20
            {
                next_val = Some(clamped_u32(val + 1));
            }
        });
    });

    if let Some(n) = next_val {
        let clamped = n.clamp(1, 20);
        set_settings(json!({ "batchConcurrency": clamped }));
        return clamped as usize;
    }
    stored as usize
}

fn clamped_u32(v: u32) -> u32 {
    v.clamp(1, 20)
}

// ============ 区域常量与通用控件 ============

pub const AWS_REGION_GROUPS: &[(&str, &[(&str, &str)])] = &[
    (
        "US",
        &[
            ("us-east-1", "us-east-1 (N. Virginia)"),
            ("us-east-2", "us-east-2 (Ohio)"),
            ("us-west-1", "us-west-1 (N. California)"),
            ("us-west-2", "us-west-2 (Oregon)"),
        ],
    ),
    (
        "Europe",
        &[
            ("eu-west-1", "eu-west-1 (Ireland)"),
            ("eu-west-2", "eu-west-2 (London)"),
            ("eu-west-3", "eu-west-3 (Paris)"),
            ("eu-central-1", "eu-central-1 (Frankfurt)"),
            ("eu-north-1", "eu-north-1 (Stockholm)"),
            ("eu-south-1", "eu-south-1 (Milan)"),
        ],
    ),
    (
        "Asia Pacific",
        &[
            ("ap-northeast-1", "ap-northeast-1 (Tokyo)"),
            ("ap-northeast-2", "ap-northeast-2 (Seoul)"),
            ("ap-northeast-3", "ap-northeast-3 (Osaka)"),
            ("ap-southeast-1", "ap-southeast-1 (Singapore)"),
            ("ap-southeast-2", "ap-southeast-2 (Sydney)"),
            ("ap-south-1", "ap-south-1 (Mumbai)"),
            ("ap-east-1", "ap-east-1 (Hong Kong)"),
        ],
    ),
    (
        "Other",
        &[
            ("ca-central-1", "ca-central-1 (Canada)"),
            ("sa-east-1", "sa-east-1 (São Paulo)"),
            ("me-south-1", "me-south-1 (Bahrain)"),
            ("af-south-1", "af-south-1 (Cape Town)"),
        ],
    ),
];

pub fn region_label(value: &str) -> String {
    if value.trim().is_empty() {
        return "-".to_string();
    }
    for (_, opts) in AWS_REGION_GROUPS {
        for (val, label) in *opts {
            if *val == value {
                return (*label).to_string();
            }
        }
    }
    format!("{value}（自定义）")
}

/// 区域选择器：预设下拉 + 支持手动输入自定义区域
pub fn region_selector_ui(ui: &mut egui::Ui, id_salt: &str, region: &mut String) {
    let selected_label = region_label(region);
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt(id_salt)
            .selected_text(selected_label)
            .width(230.0)
            .show_ui(ui, |ui| {
                for (group_name, opts) in AWS_REGION_GROUPS {
                    ui.label(strong(*group_name, 11.0).color(ui.visuals().weak_text_color()));
                    for (val, label) in *opts {
                        if ui.selectable_label(region == *val, *label).clicked() {
                            *region = (*val).to_string();
                        }
                    }
                    ui.separator();
                }
            });
        ui.add(
            egui::TextEdit::singleline(region)
                .desired_width(140.0)
                .hint_text("或输入自定义 Region"),
        );
    });
}

fn key_privacy_flags() -> (bool, bool, bool) {
    let s = get_settings();
    let mask_key = s.privacy_mode && s.key_privacy_fields.iter().any(|f| f == "apiKey");
    let mask_email = s.privacy_mode && s.key_privacy_fields.iter().any(|f| f == "email");
    let mask_note = s.privacy_mode && s.key_privacy_fields.iter().any(|f| f == "note");
    (mask_key, mask_email, mask_note)
}

fn find_key(id: &str) -> Option<KeyEntry> {
    get_key_data_arc()
        .keys
        .iter()
        .find(|entry| entry.id == id)
        .cloned()
}

fn mask_short_key(key: &str, mask: bool) -> String {
    if !mask {
        return key.to_string();
    }
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 14 {
        display_key(key, true)
    } else {
        let head: String = chars[..8].iter().collect();
        let tail: String = chars[chars.len() - 6..].iter().collect();
        format!("{head}…{tail}")
    }
}

pub(crate) fn mix_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let k = t.clamp(0.0, 1.0);
    let ch = |ca: u8, cb: u8| -> u8 {
        ((ca as f32) * (1.0 - k) + (cb as f32) * k)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(ch(a.r(), b.r()), ch(a.g(), b.g()), ch(a.b(), b.b()))
}

pub(crate) fn sub_tag_color(tier: &str) -> TagColor {
    match tier {
        "Power" => TagColor::Warning,
        "Pro_Plus" => TagColor::Purple,
        "Pro_Max" => TagColor::Error,
        "Pro" => TagColor::Processing,
        "Teams" => TagColor::Cyan,
        "Student" => TagColor::Success,
        _ => TagColor::Default,
    }
}

pub(crate) fn status_tag_color(status: &str) -> TagColor {
    match status {
        "normal" => TagColor::Success,
        "error" => TagColor::Error,
        _ => TagColor::Default,
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyGlyph {
    Power,
    Filter,
    Sort,
    Eye,
    EyeOff,
    Calendar,
    Swap,
    Edit,
    Upload,
    FileSearch,
    Plug,
    Down,
    Play,
    Stop,
    Close,
    Rollback,
}

pub(crate) fn paint_glyph(painter: &egui::Painter, rect: Rect, glyph: KeyGlyph, color: Color32) {
    let side = rect.width().min(rect.height());
    if side <= 2.0 {
        return;
    }
    let c = rect.center();
    let s = side;
    let pt = |nx: f32, ny: f32| pos2(c.x + (nx - 0.5) * s, c.y + (ny - 0.5) * s);
    let sw = (side / 14.0 * 1.25).clamp(1.0, 1.8);
    let stroke = Stroke::new(sw, color);

    match glyph {
        KeyGlyph::Power => {
            painter.line_segment([pt(0.50, 0.14), pt(0.50, 0.48)], stroke);
            let r = s * 0.34;
            let pts: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let ang = -0.90 + (i as f32 / 16.0) * 4.94;
                    c + vec2(ang.cos(), ang.sin()) * r
                })
                .collect();
            painter.add(Shape::line(pts, stroke));
        }
        KeyGlyph::Filter => {
            painter.add(Shape::line(
                vec![
                    pt(0.14, 0.22),
                    pt(0.86, 0.22),
                    pt(0.58, 0.54),
                    pt(0.58, 0.84),
                    pt(0.42, 0.76),
                    pt(0.42, 0.54),
                    pt(0.14, 0.22),
                ],
                stroke,
            ));
        }
        KeyGlyph::Sort => {
            painter.line_segment([pt(0.32, 0.20), pt(0.32, 0.80)], stroke);
            painter.add(Shape::line(
                vec![pt(0.18, 0.36), pt(0.32, 0.20), pt(0.46, 0.36)],
                stroke,
            ));
            painter.line_segment([pt(0.68, 0.20), pt(0.68, 0.80)], stroke);
            painter.add(Shape::line(
                vec![pt(0.54, 0.64), pt(0.68, 0.80), pt(0.82, 0.64)],
                stroke,
            ));
        }
        KeyGlyph::Eye | KeyGlyph::EyeOff => {
            painter.add(Shape::line(
                vec![
                    pt(0.12, 0.50),
                    pt(0.30, 0.28),
                    pt(0.50, 0.24),
                    pt(0.70, 0.28),
                    pt(0.88, 0.50),
                    pt(0.70, 0.72),
                    pt(0.50, 0.76),
                    pt(0.30, 0.72),
                    pt(0.12, 0.50),
                ],
                stroke,
            ));
            painter.circle_stroke(c, s * 0.13, stroke);
            if matches!(glyph, KeyGlyph::EyeOff) {
                painter.line_segment([pt(0.18, 0.82), pt(0.82, 0.18)], stroke);
            }
        }
        KeyGlyph::Calendar => {
            let r = Rect::from_min_max(pt(0.16, 0.24), pt(0.84, 0.84));
            painter.rect_stroke(r, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.line_segment([pt(0.16, 0.42), pt(0.84, 0.42)], stroke);
            painter.line_segment([pt(0.34, 0.14), pt(0.34, 0.30)], stroke);
            painter.line_segment([pt(0.66, 0.14), pt(0.66, 0.30)], stroke);
        }
        KeyGlyph::Swap => {
            painter.line_segment([pt(0.16, 0.36), pt(0.84, 0.36)], stroke);
            painter.add(Shape::line(
                vec![pt(0.66, 0.20), pt(0.84, 0.36)],
                stroke,
            ));
            painter.line_segment([pt(0.16, 0.64), pt(0.84, 0.64)], stroke);
            painter.add(Shape::line(
                vec![pt(0.34, 0.80), pt(0.16, 0.64)],
                stroke,
            ));
        }
        KeyGlyph::Edit => {
            painter.add(Shape::line(
                vec![
                    pt(0.56, 0.20),
                    pt(0.20, 0.20),
                    pt(0.20, 0.80),
                    pt(0.80, 0.80),
                    pt(0.80, 0.46),
                ],
                stroke,
            ));
            painter.line_segment([pt(0.46, 0.54), pt(0.84, 0.16)], stroke);
        }
        KeyGlyph::Upload => {
            painter.line_segment([pt(0.50, 0.64), pt(0.50, 0.18)], stroke);
            painter.add(Shape::line(
                vec![pt(0.32, 0.36), pt(0.50, 0.18), pt(0.68, 0.36)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![pt(0.20, 0.68), pt(0.20, 0.82), pt(0.80, 0.82), pt(0.80, 0.68)],
                stroke,
            ));
        }
        KeyGlyph::FileSearch => {
            painter.add(Shape::line(
                vec![
                    pt(0.48, 0.84),
                    pt(0.20, 0.84),
                    pt(0.20, 0.16),
                    pt(0.72, 0.16),
                    pt(0.72, 0.42),
                ],
                stroke,
            ));
            painter.line_segment([pt(0.32, 0.36), pt(0.56, 0.36)], stroke);
            painter.line_segment([pt(0.32, 0.52), pt(0.46, 0.52)], stroke);
            painter.circle_stroke(pt(0.66, 0.64), s * 0.15, stroke);
            painter.line_segment([pt(0.77, 0.75), pt(0.88, 0.86)], stroke);
        }
        KeyGlyph::Plug => {
            painter.line_segment([pt(0.40, 0.20), pt(0.40, 0.36)], stroke);
            painter.line_segment([pt(0.60, 0.20), pt(0.60, 0.36)], stroke);
            let body = Rect::from_min_max(pt(0.28, 0.36), pt(0.72, 0.64));
            painter.rect_stroke(body, CornerRadius::same(3), stroke, egui::StrokeKind::Inside);
            painter.line_segment([pt(0.50, 0.64), pt(0.50, 0.86)], stroke);
        }
        KeyGlyph::Down => {
            painter.add(Shape::line(
                vec![pt(0.24, 0.38), pt(0.50, 0.64), pt(0.76, 0.38)],
                stroke,
            ));
        }
        KeyGlyph::Play => {
            painter.add(Shape::line(
                vec![pt(0.28, 0.20), pt(0.78, 0.50), pt(0.28, 0.80), pt(0.28, 0.20)],
                stroke,
            ));
        }
        KeyGlyph::Stop => {
            let r = Rect::from_min_max(pt(0.26, 0.26), pt(0.74, 0.74));
            painter.rect_stroke(r, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
        }
        KeyGlyph::Close => {
            painter.line_segment([pt(0.24, 0.24), pt(0.76, 0.76)], stroke);
            painter.line_segment([pt(0.76, 0.24), pt(0.24, 0.76)], stroke);
        }
        KeyGlyph::Rollback => {
            painter.add(Shape::line(
                vec![pt(0.36, 0.24), pt(0.18, 0.40), pt(0.36, 0.56)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![
                    pt(0.18, 0.40),
                    pt(0.64, 0.40),
                    pt(0.80, 0.50),
                    pt(0.80, 0.68),
                    pt(0.64, 0.78),
                    pt(0.30, 0.78),
                ],
                stroke,
            ));
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn glyph_button(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    label: &str,
    kind: BtnKind,
    size: BtnSize,
    glyph: Option<KeyGlyph>,
    trailing: Option<KeyGlyph>,
) -> egui::Response {
    if glyph.is_none() && trailing.is_none() {
        return ant_button(ui, p, label, kind, size, None);
    }
    let (height, pad_x, font_sz, radius) = match size {
        BtnSize::Small => (24.0, 8.0, 12.5, 6),
        BtnSize::Middle => (32.0, 14.0, 14.0, 8),
        BtnSize::Large => (40.0, 15.0, 15.5, 8),
    };
    let icon_sz = match size {
        BtnSize::Small => 12.0,
        BtnSize::Middle => 14.0,
        BtnSize::Large => 15.0,
    };
    let lead_gap = if glyph.is_some() && !label.is_empty() {
        5.0
    } else {
        0.0
    };
    let trail_gap = if trailing.is_some() && !label.is_empty() {
        4.0
    } else {
        0.0
    };
    let font = FontId::proportional(font_sz);
    let measure = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), p.text_primary);
    let mut content_w = measure.size().x;
    if glyph.is_some() {
        content_w += icon_sz + lead_gap;
    }
    if trailing.is_some() {
        content_w += icon_sz * 0.85 + trail_gap;
    }
    let w = if label.is_empty() && glyph.is_some() {
        height
    } else {
        (pad_x * 2.0 + content_w).max(height)
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), Sense::click());
    if resp.hovered() && ui.is_enabled() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let hovered = enabled && resp.hovered();
        let active = enabled && resp.is_pointer_button_down_on();
        let (fill, stroke_col, fg) = match kind {
            BtnKind::Primary => {
                let c = if !enabled {
                    p.text_disabled
                } else if active || hovered {
                    p.primary_hover
                } else {
                    p.primary
                };
                (c, Some(c), Color32::WHITE)
            }
            BtnKind::Default | BtnKind::Dashed => {
                let border = if !enabled {
                    p.border
                } else if active {
                    p.primary
                } else if hovered {
                    p.primary_hover
                } else {
                    p.border_control
                };
                let text = if !enabled {
                    p.text_disabled
                } else if active {
                    p.primary
                } else if hovered {
                    p.primary_hover
                } else {
                    p.text_primary
                };
                (
                    if enabled { p.bg_card } else { p.bg_block },
                    Some(border),
                    text,
                )
            }
            BtnKind::Text => (
                if hovered {
                    p.fill_hover
                } else {
                    Color32::TRANSPARENT
                },
                None,
                if enabled {
                    p.text_primary
                } else {
                    p.text_disabled
                },
            ),
            BtnKind::Link => (
                Color32::TRANSPARENT,
                None,
                if !enabled {
                    p.text_disabled
                } else if hovered {
                    p.primary_hover
                } else {
                    p.primary
                },
            ),
            BtnKind::Danger => {
                let bg = if hovered {
                    Color32::from_rgba_unmultiplied(p.danger.r(), p.danger.g(), p.danger.b(), 14)
                } else {
                    p.bg_card
                };
                let fg = if enabled { p.danger } else { p.text_disabled };
                (bg, Some(fg), fg)
            }
        };

        let painter = ui.painter();
        let stroke = stroke_col.map_or(Stroke::NONE, |sc| Stroke::new(1.0, sc));
        painter.rect(
            rect,
            CornerRadius::same(radius),
            fill,
            stroke,
            egui::StrokeKind::Inside,
        );

        let mut cur_x = rect.center().x - content_w * 0.5;
        if let Some(gl) = glyph {
            let ir = Rect::from_min_size(
                pos2(cur_x, rect.center().y - icon_sz * 0.5),
                Vec2::splat(icon_sz),
            );
            paint_glyph(painter, ir, gl, fg);
            cur_x += icon_sz + lead_gap;
        }
        if !label.is_empty() {
            let galley = painter.layout_no_wrap(label.to_string(), font, fg);
            painter.galley(
                pos2(cur_x, rect.center().y - galley.size().y * 0.5),
                galley,
                fg,
            );
            cur_x += measure.size().x + trail_gap;
        }
        if let Some(tr) = trailing {
            let tr_sz = icon_sz * 0.85;
            let ir = Rect::from_min_size(
                pos2(cur_x, rect.center().y - tr_sz * 0.5),
                Vec2::splat(tr_sz),
            );
            paint_glyph(painter, ir, tr, fg);
        }
    }
    resp
}

pub(crate) fn solid_danger_button(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    label: &str,
    size: BtnSize,
    glyph: Option<KeyGlyph>,
) -> egui::Response {
    let (height, pad_x, font_sz, radius) = match size {
        BtnSize::Small => (24.0, 8.0, 12.5, 6),
        BtnSize::Middle => (32.0, 14.0, 14.0, 8),
        BtnSize::Large => (40.0, 15.0, 15.5, 8),
    };
    let icon_sz = match size {
        BtnSize::Small => 12.0,
        BtnSize::Middle => 14.0,
        BtnSize::Large => 15.0,
    };
    let gap = if glyph.is_some() && !label.is_empty() {
        6.0
    } else {
        0.0
    };
    let font = FontId::proportional(font_sz);
    let measure = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), Color32::WHITE);
    let content_w = if glyph.is_some() {
        icon_sz + gap + measure.size().x
    } else {
        measure.size().x
    };
    let w = (pad_x * 2.0 + content_w).max(height);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), Sense::click());
    if resp.hovered() && ui.is_enabled() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let bg = if !enabled {
            p.text_disabled
        } else if resp.hovered() {
            mix_color(p.danger, Color32::WHITE, 0.14)
        } else {
            p.danger
        };
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(radius), bg);
        let mut cur_x = rect.center().x - content_w * 0.5;
        if let Some(gl) = glyph {
            let ir = Rect::from_min_size(
                pos2(cur_x, rect.center().y - icon_sz * 0.5),
                Vec2::splat(icon_sz),
            );
            paint_glyph(painter, ir, gl, Color32::WHITE);
            cur_x += icon_sz + gap;
        }
        if !label.is_empty() {
            let galley = painter.layout_no_wrap(label.to_string(), font, Color32::WHITE);
            painter.galley(
                pos2(cur_x, rect.center().y - galley.size().y * 0.5),
                galley,
                Color32::WHITE,
            );
        }
    }
    resp
}

pub(crate) fn badge_count_overlay(ui: &egui::Ui, btn_rect: Rect, count: usize, p: &ThemePalette) {
    if count == 0 {
        return;
    }
    let text = if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    };
    let font = FontId::proportional(10.0);
    let galley = ui.painter().layout_no_wrap(text, font, Color32::WHITE);
    let w = (galley.size().x + 8.0).max(16.0);
    let h = 16.0;
    let badge_rect = Rect::from_center_size(
        pos2(btn_rect.max.x - 2.0, btn_rect.min.y + 1.0),
        vec2(w, h),
    );
    let painter = ui.painter();
    painter.rect(
        badge_rect,
        CornerRadius::same(8),
        p.danger,
        Stroke::new(1.0, p.bg_card),
        egui::StrokeKind::Outside,
    );
    painter.galley(
        pos2(
            badge_rect.center().x - galley.size().x * 0.5,
            badge_rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        Color32::WHITE,
    );
}

#[allow(dead_code)]
pub fn primary_button(label: impl Into<String>, palette: &ThemePalette) -> egui::Button<'static> {
    egui::Button::new(RichText::new(label.into()).color(Color32::WHITE)).fill(palette.primary)
}

pub fn alert_box(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    color: Color32,
    title: &str,
    body: Option<&str>,
) {
    let tag_kind = if color == palette.danger {
        TagColor::Error
    } else if color == palette.warning {
        TagColor::Warning
    } else if color == palette.success {
        TagColor::Success
    } else {
        TagColor::Processing
    };
    let (bg, border, fg) = palette.tag(tag_kind);
    let icon = if color == palette.danger {
        Icon::AlertTriangle
    } else if color == palette.warning {
        Icon::AlertTriangle
    } else if color == palette.success {
        Icon::Check
    } else {
        Icon::Info
    };
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                paint_icon(ui.painter(), ir, icon, color);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    if let Some(desc) = body.filter(|s| !s.is_empty()) {
                        ui.label(strong(title, 13.5).color(palette.text_primary));
                        ui.label(RichText::new(desc).size(12.5).color(palette.text_secondary));
                    } else {
                        ui.label(RichText::new(title).size(13.0).color(if tag_kind == TagColor::Error { fg } else { palette.text_primary }));
                    }
                });
            });
        });
}

// ============ 1. 添加单个 API Key ============

#[derive(Default)]
struct AddKeyState {
    open: bool,
    key: String,
    region: String,
    note: String,
    busy: bool,
    result: Arc<Mutex<Option<Result<Option<String>, String>>>>,
}

impl AddKeyState {
    fn open(&mut self) {
        let data = get_key_data_arc();
        self.open = true;
        self.key.clear();
        self.note.clear();
        self.region = if data.region.is_empty() {
            DEFAULT_REGION.to_string()
        } else {
            data.region.clone()
        };
        self.busy = false;
        *self.result.lock().unwrap() = None;
    }

    fn submit(&mut self) {
        if self.busy {
            return;
        }
        let raw_key = self.key.trim().to_string();
        let note = self.note.clone();
        let region = self.region.trim().to_string();
        if raw_key.is_empty() {
            toast("warn", "请输入 API Key");
            return;
        }
        self.busy = true;
        let out = self.result.clone();
        spawn(async move {
            let res = match add_key(
                &raw_key,
                if note.trim().is_empty() {
                    None
                } else {
                    Some(note.as_str())
                },
                if region.is_empty() {
                    None
                } else {
                    Some(region.as_str())
                },
            ) {
                Ok(data) => {
                    let added_id = data
                        .keys
                        .iter()
                        .find(|e| e.key == raw_key)
                        .map(|e| e.id.clone());
                    if let Some(id) = added_id {
                        match sync_key(&id).await {
                            Ok(_) => Ok(None),
                            Err(err) => Ok(Some(err)),
                        }
                    } else {
                        Ok(None)
                    }
                }
                Err(err) => Err(err),
            };
            *out.lock().unwrap() = Some(res);
            repaint();
        });
    }

    fn show(&mut self, ctx: &egui::Context, shared: &UiShared<'_>) {
        if !self.open {
            return;
        }
        if let Some(res) = self.result.lock().unwrap().take() {
            self.busy = false;
            match res {
                Ok(None) => {
                    toast("success", "API Key 已添加并校验通过");
                    self.open = false;
                }
                Ok(Some(verify_err)) => {
                    toast("warn", format!("Key 已保存，但远端校验失败：{verify_err}"));
                    self.open = false;
                }
                Err(err) => {
                    toast("error", err);
                }
            }
        }

        let mut open = self.open;
        let palette = shared.palette;
        modal_window(ctx, "key_add_modal", "添加 Kiro API Key", 480.0, &mut open, |ui| {
            ui.label(strong("API Key *", 13.5).color(palette.text_primary));
            let key_resp = ui.add_enabled(
                !self.busy,
                egui::TextEdit::singleline(&mut self.key)
                    .desired_width(f32::INFINITY)
                    .font(egui::TextStyle::Monospace)
                    .hint_text("ksk_..."),
            );
            ui.add_space(10.0);

            ui.label(strong("区域 *", 13.5).color(palette.text_primary));
            ui.add_enabled_ui(!self.busy, |ui| {
                region_selector_ui(ui, "key_add_region", &mut self.region);
            });
            ui.label(
                RichText::new("不同 Key 可能属于不同区域，选错会导致额度查询与请求失败")
                    .size(12.0)
                    .color(palette.text_muted),
            );
            ui.add_space(10.0);

            ui.label(strong("备注", 13.5).color(palette.text_primary));
            let note_resp = ui.add_enabled(
                !self.busy,
                egui::TextEdit::singleline(&mut self.note)
                    .desired_width(f32::INFINITY)
                    .hint_text("例如：主力 Key"),
            );
            let enter = (key_resp.lost_focus() || note_resp.lost_focus())
                && ui.input(|i| i.key_pressed(egui::Key::Enter));

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let submit_btn = ui.add_enabled_ui(!self.busy, |ui| {
                        ant_button(
                            ui,
                            palette,
                            if self.busy { "校验中…" } else { "确定" },
                            BtnKind::Primary,
                            BtnSize::Middle,
                            None,
                        )
                    });
                    if submit_btn.inner.clicked() || enter {
                        self.submit();
                    }
                    if ui
                        .add_enabled_ui(!self.busy, |ui| {
                            ant_button(ui, palette, "取消", BtnKind::Default, BtnSize::Middle, None)
                        })
                        .inner
                        .clicked()
                    {
                        self.open = false;
                    }
                    if self.busy {
                        ui.spinner();
                    }
                });
            });
        });
        if !self.busy {
            self.open = open && self.open;
        }
    }
}

// ============ 2. 批量导入 API Key（含逐项实时进度与状态筛选） ============

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImportKeyRowState {
    Pending,
    Running,
    Ok,
    Skipped,
    Fail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ImportKeyFilter {
    #[default]
    All,
    Ok,
    Skipped,
    Fail,
}

#[derive(Clone)]
struct ImportKeyRow {
    index: usize,
    api_key: String,
    email: String,
    tier: String,
    state: ImportKeyRowState,
    error: String,
}

#[derive(Default)]
struct ImportKeysState {
    open: bool,
    text: String,
    region: String,
    rows: Arc<Mutex<Vec<ImportKeyRow>>>,
    running: Arc<Mutex<bool>>,
    started: bool,
    filter: ImportKeyFilter,
    cancel: Option<CancellationToken>,
}

impl ImportKeysState {
    fn open(&mut self) {
        if let Some(tok) = self.cancel.take() {
            tok.cancel();
        }
        let data = get_key_data_arc();
        self.open = true;
        self.text.clear();
        self.region = if data.region.is_empty() {
            DEFAULT_REGION.to_string()
        } else {
            data.region.clone()
        };
        self.rows.lock().unwrap().clear();
        *self.running.lock().unwrap() = false;
        self.started = false;
        self.filter = ImportKeyFilter::All;
    }

    fn abort(&mut self) {
        if let Some(tok) = self.cancel.take() {
            tok.cancel();
        }
    }

    fn submit(&mut self) {
        if *self.running.lock().unwrap() {
            return;
        }
        let raw_lines: Vec<String> = self
            .text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        if raw_lines.is_empty() {
            toast("warn", "请输入要导入的 API Key");
            return;
        }
        let region = self.region.trim().to_string();
        let region_opt = (!region.is_empty()).then_some(region.as_str());

        let existing: HashSet<String> = get_key_data_arc()
            .keys
            .iter()
            .map(|e| e.key.clone())
            .collect();
        let mut seen_batch: HashSet<String> = HashSet::new();
        let mut built_rows: Vec<ImportKeyRow> = Vec::with_capacity(raw_lines.len());
        let mut to_sync: Vec<(usize, String)> = Vec::new();

        for (idx, line) in raw_lines.into_iter().enumerate() {
            if existing.contains(&line) {
                built_rows.push(ImportKeyRow {
                    index: idx,
                    api_key: line,
                    email: String::new(),
                    tier: String::new(),
                    state: ImportKeyRowState::Skipped,
                    error: "已存在".to_string(),
                });
                continue;
            }
            if !seen_batch.insert(line.clone()) {
                built_rows.push(ImportKeyRow {
                    index: idx,
                    api_key: line,
                    email: String::new(),
                    tier: String::new(),
                    state: ImportKeyRowState::Skipped,
                    error: "批次内重复".to_string(),
                });
                continue;
            }
            match add_key(&line, None, region_opt) {
                Ok(data) => {
                    if let Some(entry) = data.keys.iter().find(|k| k.key == line) {
                        to_sync.push((idx, entry.id.clone()));
                        built_rows.push(ImportKeyRow {
                            index: idx,
                            api_key: line,
                            email: String::new(),
                            tier: String::new(),
                            state: ImportKeyRowState::Pending,
                            error: String::new(),
                        });
                    } else {
                        built_rows.push(ImportKeyRow {
                            index: idx,
                            api_key: line,
                            email: String::new(),
                            tier: String::new(),
                            state: ImportKeyRowState::Ok,
                            error: String::new(),
                        });
                    }
                }
                Err(e) => {
                    built_rows.push(ImportKeyRow {
                        index: idx,
                        api_key: line,
                        email: String::new(),
                        tier: String::new(),
                        state: ImportKeyRowState::Fail,
                        error: e,
                    });
                }
            }
        }

        let added = to_sync.len();
        let skipped = built_rows
            .iter()
            .filter(|r| r.state == ImportKeyRowState::Skipped)
            .count();
        let failed_pre = built_rows
            .iter()
            .filter(|r| r.state == ImportKeyRowState::Fail)
            .count();
        *self.rows.lock().unwrap() = built_rows;
        self.started = true;
        self.filter = ImportKeyFilter::All;

        if to_sync.is_empty() {
            toast(
                if failed_pre > 0 { "warning" } else { "info" },
                format!("已添加 {added} 个，跳过 {skipped} 个，失败 {failed_pre} 个"),
            );
            return;
        }

        let cancel = CancellationToken::new();
        self.cancel = Some(cancel.clone());
        *self.running.lock().unwrap() = true;
        let rows_arc = self.rows.clone();
        let running_arc = self.running.clone();
        let conc = get_settings().batch_concurrency.clamp(1, 20) as usize;

        spawn(async move {
            let sem = Arc::new(Semaphore::new(conc));
            let mut handles = Vec::with_capacity(to_sync.len());
            for (idx, id) in to_sync {
                let permit = sem.clone().acquire_owned().await;
                let cancel_item = cancel.clone();
                let r_arc = rows_arc.clone();
                handles.push(spawn(async move {
                    let _permit = permit;
                    if cancel_item.is_cancelled() {
                        return;
                    }
                    {
                        let mut rows = r_arc.lock().unwrap();
                        if let Some(r) = rows.get_mut(idx) {
                            r.state = ImportKeyRowState::Running;
                        }
                    }
                    repaint();

                    let res = sync_key(&id).await;
                    let mut rows = r_arc.lock().unwrap();
                    if let Some(r) = rows.get_mut(idx) {
                        match res {
                            Ok(data) => {
                                let entry = data.keys.iter().find(|k| k.id == id);
                                r.email = entry
                                    .and_then(|e| e.email.clone())
                                    .unwrap_or_default();
                                r.tier = entry
                                    .and_then(|e| e.subscription.clone())
                                    .unwrap_or_default();
                                if let Some(err) = entry
                                    .and_then(|e| e.last_error.as_deref())
                                    .filter(|s| !s.is_empty())
                                {
                                    r.state = ImportKeyRowState::Fail;
                                    r.error = err.to_string();
                                } else {
                                    r.state = ImportKeyRowState::Ok;
                                    r.error.clear();
                                }
                            }
                            Err(e) => {
                                r.state = ImportKeyRowState::Fail;
                                r.error = e;
                            }
                        }
                    }
                    drop(rows);
                    repaint();
                }));
            }
            for h in handles {
                let _ = h.await;
            }
            mark_manual_full_sync();
            let (ok_c, sk_c, fl_c) = {
                let mut rows = rows_arc.lock().unwrap();
                for r in rows.iter_mut() {
                    if r.state == ImportKeyRowState::Running {
                        r.state = ImportKeyRowState::Pending;
                    }
                }
                (
                    rows.iter().filter(|r| r.state == ImportKeyRowState::Ok).count(),
                    rows.iter().filter(|r| r.state == ImportKeyRowState::Skipped).count(),
                    rows.iter().filter(|r| r.state == ImportKeyRowState::Fail).count(),
                )
            };
            *running_arc.lock().unwrap() = false;
            toast(
                if fl_c > 0 { "warning" } else { "success" },
                format!(
                    "{}：{} {ok_c}，{} {sk_c}，{} {fl_c}",
                    tr("accountIo.importFinished", "导入完成"),
                    tr("common.success", "成功"),
                    tr("accountIo.skipTag", "跳过"),
                    tr("common.failed", "失败"),
                ),
            );
            repaint();
        });
    }

    fn show(&mut self, ctx: &egui::Context, shared: &UiShared<'_>) {
        if !self.open {
            return;
        }
        let mut open = self.open;
        let palette = shared.palette;
        let (mask_key, mask_email, _) = key_privacy_flags();
        let running = *self.running.lock().unwrap();
        let rows = self.rows.lock().unwrap().clone();
        let total = rows.len();
        let ok_cnt = rows
            .iter()
            .filter(|r| r.state == ImportKeyRowState::Ok)
            .count();
        let skip_cnt = rows
            .iter()
            .filter(|r| r.state == ImportKeyRowState::Skipped)
            .count();
        let fail_cnt = rows
            .iter()
            .filter(|r| r.state == ImportKeyRowState::Fail)
            .count();
        let done_cnt = ok_cnt + skip_cnt + fail_cnt;

        let title = tr("keysUi.importTitle", "批量导入 API Key");
        modal_window(ctx, "key_import_modal", &title, 620.0, &mut open, |ui| {
            ui.label(strong("区域 *", 13.5).color(palette.text_primary));
            ui.add_enabled_ui(!running, |ui| {
                region_selector_ui(ui, "key_import_region", &mut self.region);
            });
            ui.label(
                RichText::new(tr(
                    "keysUi.importRegionHint",
                    "本批 Key 共用该区域，导入后可在卡片上逐个调整",
                ))
                .size(12.0)
                .color(palette.text_muted),
            );
            ui.add_space(10.0);

            if !self.started {
                ui.horizontal(|ui| {
                    ui.label(strong("API Key *", 13.5).color(palette.text_primary));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled_ui(!running, |ui| {
                                ant_button(
                                    ui,
                                    palette,
                                    "粘贴",
                                    BtnKind::Default,
                                    BtnSize::Small,
                                    Some(Icon::Copy),
                                )
                            })
                            .inner
                            .clicked()
                        {
                            match arboard::Clipboard::new().and_then(|mut cb| cb.get_text()) {
                                Ok(clip) => {
                                    let trimmed = clip.trim();
                                    if trimmed.is_empty() {
                                        toast("info", "剪贴板是空的");
                                    } else if self.text.trim().is_empty() {
                                        self.text = trimmed.to_string();
                                    } else {
                                        self.text = format!("{}\n{}", self.text.trim_end(), trimmed);
                                    }
                                }
                                Err(e) => toast("error", format!("读取剪贴板失败：{e}")),
                            }
                        }
                    });
                });
                egui::ScrollArea::vertical()
                    .id_salt("key_import_scroll")
                    .max_height(210.0)
                    .show(ui, |ui| {
                        ui.add_enabled(
                            !running,
                            egui::TextEdit::multiline(&mut self.text)
                                .desired_width(f32::INFINITY)
                                .desired_rows(9)
                                .font(egui::TextStyle::Monospace)
                                .hint_text(tr(
                                    "keysUi.importPlaceholder",
                                    "每行一个 ksk_ 开头的 API Key，自动忽略空行和重复项",
                                )),
                        );
                    });
            } else {
                let frac = if total > 0 {
                    (done_cnt as f32 / total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ui.add(egui::ProgressBar::new(frac).text(format!(
                    "{} {done_cnt} / {total}",
                    if running {
                        tr("accountIo.rowImporting", "导入中")
                    } else {
                        tr("accountIo.importFinished", "导入完成")
                    }
                )));
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                    let all_lbl = format!("{}（{total}）", tr("common.all", "全部"));
                    let ok_lbl = format!("{}（{ok_cnt}）", tr("common.success", "成功"));
                    let sk_lbl = format!("{}（{skip_cnt}）", tr("accountIo.skipTag", "跳过"));
                    let fl_lbl = format!("{}（{fail_cnt}）", tr("common.failed", "失败"));
                    if chip_toggle(ui, palette, &all_lbl, self.filter == ImportKeyFilter::All)
                        .clicked()
                    {
                        self.filter = ImportKeyFilter::All;
                    }
                    if chip_toggle(ui, palette, &ok_lbl, self.filter == ImportKeyFilter::Ok)
                        .clicked()
                    {
                        self.filter = ImportKeyFilter::Ok;
                    }
                    if chip_toggle(
                        ui,
                        palette,
                        &sk_lbl,
                        self.filter == ImportKeyFilter::Skipped,
                    )
                    .clicked()
                    {
                        self.filter = ImportKeyFilter::Skipped;
                    }
                    if chip_toggle(ui, palette, &fl_lbl, self.filter == ImportKeyFilter::Fail)
                        .clicked()
                    {
                        self.filter = ImportKeyFilter::Fail;
                    }
                });
                ui.add_space(6.0);

                let visible: Vec<&ImportKeyRow> = rows
                    .iter()
                    .filter(|r| match self.filter {
                        ImportKeyFilter::All => true,
                        ImportKeyFilter::Ok => r.state == ImportKeyRowState::Ok,
                        ImportKeyFilter::Skipped => r.state == ImportKeyRowState::Skipped,
                        ImportKeyFilter::Fail => r.state == ImportKeyRowState::Fail,
                    })
                    .collect();

                if visible.is_empty() {
                    ui.label(
                        RichText::new(tr("accountIo.importEmpty", "暂无符合条件的条目"))
                            .small()
                            .color(palette.text_muted),
                    );
                } else {
                    egui::ScrollArea::vertical()
                        .id_salt("key_import_progress_scroll")
                        .max_height(240.0)
                        .show(ui, |ui| {
                            for row in visible {
                                Frame::new()
                                    .fill(palette.bg_card)
                                    .stroke(Stroke::new(1.0, palette.border))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::symmetric(10, 6))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(format!("{}", row.index + 1))
                                                    .small()
                                                    .monospace()
                                                    .color(palette.text_muted),
                                            );
                                            ui.vertical(|ui| {
                                                ui.label(
                                                    RichText::new(mask_short_key(
                                                        &row.api_key,
                                                        mask_key,
                                                    ))
                                                    .size(12.5)
                                                    .monospace()
                                                    .color(palette.text_primary),
                                                );
                                                if !row.email.is_empty() {
                                                    ui.label(
                                                        RichText::new(display_email(
                                                            &row.email,
                                                            mask_email,
                                                        ))
                                                        .size(11.0)
                                                        .color(palette.text_muted),
                                                    );
                                                }
                                            });
                                            if !row.tier.is_empty() {
                                                let _ = ant_tag(
                                                    ui,
                                                    palette,
                                                    &row.tier,
                                                    sub_tag_color(&row.tier),
                                                );
                                            }
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| match row.state {
                                                    ImportKeyRowState::Pending => {
                                                        ui.label(
                                                            RichText::new(tr(
                                                                "accountIo.rowWaiting",
                                                                "等待导入",
                                                            ))
                                                            .small()
                                                            .color(palette.text_muted),
                                                        );
                                                    }
                                                    ImportKeyRowState::Running => {
                                                        ui.label(
                                                            RichText::new(tr(
                                                                "accountIo.rowImporting",
                                                                "导入中",
                                                            ))
                                                            .small()
                                                            .color(palette.primary),
                                                        );
                                                        ui.spinner();
                                                    }
                                                    ImportKeyRowState::Ok => {
                                                        let _ = ant_tag(
                                                            ui,
                                                            palette,
                                                            &tr("accountIo.rowImported", "已导入"),
                                                            TagColor::Success,
                                                        );
                                                    }
                                                    ImportKeyRowState::Skipped => {
                                                        let r = ant_tag(
                                                            ui,
                                                            palette,
                                                            &tr("accountIo.rowSkipped", "已跳过"),
                                                            TagColor::Warning,
                                                        );
                                                        if !row.error.is_empty() {
                                                            r.on_hover_text(&row.error);
                                                        }
                                                    }
                                                    ImportKeyRowState::Fail => {
                                                        let _ = ant_tag(
                                                            ui,
                                                            palette,
                                                            &tr("common.failed", "失败"),
                                                            TagColor::Error,
                                                        );
                                                        if !row.error.is_empty() {
                                                            let mut safe_err = row.error.clone();
                                                            if row.api_key.starts_with("ksk_")
                                                                && row.api_key.len() > 4
                                                            {
                                                                safe_err = safe_err.replace(
                                                                    &row.api_key,
                                                                    &display_key(
                                                                        &row.api_key,
                                                                        true,
                                                                    ),
                                                                );
                                                            }
                                                            ui.label(
                                                                RichText::new(&safe_err)
                                                                    .small()
                                                                    .color(palette.danger),
                                                            )
                                                            .on_hover_text(&safe_err);
                                                        }
                                                    }
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(4.0);
                            }
                        });
                }
            }

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let _ = batch_concurrency_stepper(ui, palette, running);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if running {
                        if solid_danger_button(
                            ui,
                            palette,
                            &tr("keysUi.abort", "中止"),
                            BtnSize::Middle,
                            Some(KeyGlyph::Stop),
                        )
                        .clicked()
                        {
                            self.abort();
                        }
                    } else if !self.started {
                        if ant_button(
                            ui,
                            palette,
                            &tr("common.import", "导入"),
                            BtnKind::Primary,
                            BtnSize::Middle,
                            Some(Icon::Download),
                        )
                        .clicked()
                        {
                            self.submit();
                        }
                    } else if ant_button(
                        ui,
                        palette,
                        "继续导入",
                        BtnKind::Primary,
                        BtnSize::Middle,
                        Some(Icon::Plus),
                    )
                    .clicked()
                    {
                        self.started = false;
                        self.text.clear();
                        self.rows.lock().unwrap().clear();
                    }
                    if ant_button(
                        ui,
                        palette,
                        &tr("common.close", "关闭"),
                        BtnKind::Default,
                        BtnSize::Middle,
                        None,
                    )
                    .clicked()
                    {
                        if running {
                            self.abort();
                        }
                        self.open = false;
                    }
                });
            });
        });
        if !running {
            self.open = open && self.open;
        }
    }
}

// ============ 3. 导出 API Key ============

#[derive(Default)]
pub struct ExportApiKeysModalState {
    pub open: bool,
    selected_ids: Vec<String>,
    with_region: bool,
    busy: bool,
    export_done: Arc<Mutex<Option<Result<(bool, usize), String>>>>,
}

impl ExportApiKeysModalState {
    pub fn open_with(&mut self, selected_ids: Vec<String>) {
        self.open = true;
        self.selected_ids = selected_ids;
        self.with_region = true;
        self.busy = false;
        *self.export_done.lock().unwrap() = None;
    }

    fn resolve_targets(&self) -> Vec<KeyEntry> {
        let arc = get_key_data_arc();
        let all = &arc.keys;
        if self.selected_ids.is_empty() {
            return all.clone();
        }
        let set: HashSet<&str> = self.selected_ids.iter().map(String::as_str).collect();
        let selected: Vec<KeyEntry> = all
            .iter()
            .filter(|e| set.contains(e.id.as_str()))
            .cloned()
            .collect();
        if selected.is_empty() {
            all.clone()
        } else {
            selected
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, shared: &UiShared<'_>, id_salt: &str) {
        if !self.open {
            return;
        }
        if let Some(res) = self.export_done.lock().unwrap().take() {
            self.busy = false;
            match res {
                Ok((true, count)) => {
                    toast("success", format!("已导出 {count} 个 API Key"));
                    self.open = false;
                }
                Ok((false, _)) => {}
                Err(e) => toast("error", e),
            }
        }

        let palette = shared.palette;
        let all_count = get_key_data_arc().keys.len();
        let targets = self.resolve_targets();
        let count = targets.len();
        let is_subset = !self.selected_ids.is_empty() && count < all_count;
        let scope_text = if is_subset {
            format!("已选 {count} 个")
        } else {
            format!("全部 {count} 个")
        };
        let count_suffix = if count > 1 {
            format!("（{count}个）")
        } else {
            String::new()
        };

        let mut open = self.open;
        modal_window(ctx, id_salt, "导出 API Key", 560.0, &mut open, |ui| {
            ui.horizontal(|ui| {
                ui.label(strong("导出范围", 13.5).color(palette.text_primary));
                let _ = ant_tag(ui, palette, &scope_text, TagColor::Default);
            });
            ui.add_space(10.0);

            ui.columns(2, |cols| {
                for (idx, (is_region, ic, title, desc)) in [
                    (true, Icon::Globe, "APIKey-地区", "每行 apikey----地区，可回导并还原区域"),
                    (false, Icon::Key, "APIKey", "每行一个完整 Key，便于直接粘贴使用"),
                ]
                .into_iter()
                .enumerate()
                {
                    let selected = self.with_region == is_region;
                    let stroke = if selected {
                        Stroke::new(1.5, palette.primary)
                    } else {
                        Stroke::new(1.0, palette.border)
                    };
                    let fill = if selected {
                        palette.bg_block
                    } else {
                        palette.bg_card
                    };
                    let resp = Frame::new()
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(12))
                        .show(&mut cols[idx], |ui| {
                            ui.set_min_height(60.0);
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let (ir, _) =
                                    ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                                paint_icon(
                                    ui.painter(),
                                    ir,
                                    ic,
                                    if selected {
                                        palette.primary
                                    } else {
                                        palette.text_primary
                                    },
                                );
                                ui.label(strong(title, 13.5).color(palette.text_primary));
                            });
                            ui.add_space(4.0);
                            ui.label(RichText::new(desc).size(12.0).color(palette.text_muted));
                        })
                        .response
                        .interact(egui::Sense::click());
                    if resp.hovered() {
                        cols[idx].ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        self.with_region = is_region;
                    }
                }
            });

            ui.add_space(10.0);
            alert_box(
                ui,
                palette,
                palette.warning,
                "两种格式都包含可直接使用的完整 API Key，导出后请妥善保管，不要上传到公开位置。",
                None,
            );

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled_ui(!self.busy && count > 0, |ui| {
                            glyph_button(
                                ui,
                                palette,
                                &format!("导出{count_suffix}"),
                                BtnKind::Primary,
                                BtnSize::Middle,
                                Some(KeyGlyph::Upload),
                                None,
                            )
                        })
                        .inner
                        .clicked()
                    {
                        let content = build_api_key_export_content(self.with_region, &targets);
                        let filename = api_key_export_filename();
                        let out = self.export_done.clone();
                        self.busy = true;
                        spawn(async move {
                            let res = export_to_file(&content, &filename).await.map(|v| {
                                let saved = v
                                    .get("saved")
                                    .and_then(|s| s.as_bool())
                                    .unwrap_or(false);
                                (saved, count)
                            });
                            *out.lock().unwrap() = Some(res);
                            repaint();
                        });
                    }
                    if ui
                        .add_enabled_ui(!self.busy && count > 0, |ui| {
                            ant_button(
                                ui,
                                palette,
                                &format!("复制到剪贴板{count_suffix}"),
                                BtnKind::Default,
                                BtnSize::Middle,
                                Some(Icon::Copy),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        let content = build_api_key_export_content(self.with_region, &targets);
                        match copy_to_clipboard(&content) {
                            Ok(()) => {
                                toast("success", format!("已复制 {count} 个 API Key 到剪贴板"));
                                self.open = false;
                            }
                            Err(e) => toast("error", e),
                        }
                    }
                    if ui
                        .add_enabled_ui(!self.busy, |ui| {
                            ant_button(ui, palette, "取消", BtnKind::Default, BtnSize::Middle, None)
                        })
                        .inner
                        .clicked()
                    {
                        self.open = false;
                    }
                    if self.busy {
                        ui.spinner();
                    }
                });
            });
        });
        if !self.busy {
            self.open = open && self.open;
        }
    }
}

// ============ 4. 在线测活（流式对话 + 原始请求追踪） ============

const DEFAULT_TEST_PROMPT: &str = "你的具体模型名称，以及当前具体时间，打印出来！";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum TraceFrameView {
    #[default]
    Brief,
    All,
    Json,
}

#[derive(Default)]
struct KeyTestState {
    open: bool,
    key_id: String,
    models: Vec<KeyModelInfo>,
    models_loading: bool,
    models_error: String,
    models_rx: Arc<Mutex<Option<(String, Result<Vec<KeyModelInfo>, String>)>>>,

    selected_model_idx: usize,
    selected_effort: Option<String>,
    prompt: String,

    running: bool,
    request_id: String,
    output: String,
    result: Option<ChatTestResult>,
    raw_trace: Option<ChatRawTrace>,
    error: String,
    cancel_token: Option<CancellationToken>,
    chat_rx: Arc<Mutex<Option<(String, Result<ChatTestResult, (String, ChatRawTrace)>)>>>,

    raw_modal_open: bool,
    raw_expanded_attempt: Option<usize>,
    raw_view: TraceFrameView,
    raw_revealed_auth: HashSet<usize>,
}

impl KeyTestState {
    fn open(&mut self, key_id: String) {
        self.open = true;
        self.key_id = key_id;
        self.models.clear();
        self.models_loading = false;
        self.models_error.clear();
        self.selected_model_idx = 0;
        self.selected_effort = None;
        self.prompt = DEFAULT_TEST_PROMPT.to_string();
        self.running = false;
        self.request_id.clear();
        self.output.clear();
        self.result = None;
        self.raw_trace = None;
        self.error.clear();
        if let Some(tok) = self.cancel_token.take() {
            tok.cancel();
        }
        *self.models_rx.lock().unwrap() = None;
        *self.chat_rx.lock().unwrap() = None;
        self.raw_modal_open = false;
        self.raw_expanded_attempt = None;
        self.raw_view = TraceFrameView::Brief;
        self.raw_revealed_auth.clear();
        self.load_models();
    }

    fn load_models(&mut self) {
        let key_id = self.key_id.clone();
        if key_id.is_empty() {
            return;
        }
        self.models_loading = true;
        self.models_error.clear();
        self.models.clear();
        let out = self.models_rx.clone();
        spawn(async move {
            let res = list_key_models(&key_id).await;
            *out.lock().unwrap() = Some((key_id, res));
            repaint();
        });
    }

    fn sync_effort_for_selected(&mut self) {
        let Some(model) = self.models.get(self.selected_model_idx) else {
            self.selected_effort = None;
            return;
        };
        if let Some(ref eff) = model.effort {
            let valid = self
                .selected_effort
                .as_deref()
                .is_some_and(|v| eff.options.iter().any(|o| o == v));
            if !valid {
                self.selected_effort = eff
                    .default
                    .clone()
                    .or_else(|| eff.options.first().cloned());
            }
        } else {
            self.selected_effort = None;
        }
    }

    fn start_test(&mut self) {
        if self.running {
            return;
        }
        let text = self.prompt.trim().to_string();
        if text.is_empty() {
            toast("warn", "请输入要发送的内容");
            return;
        }
        let Some(model) = self.models.get(self.selected_model_idx).cloned() else {
            toast("warn", "请选择模型");
            return;
        };
        let Some(entry) = find_key(&self.key_id) else {
            toast("error", "未找到该 API Key");
            return;
        };

        let req_id = format!("key-{}-{}", entry.id, now_ms());
        let cancel = CancellationToken::new();
        self.cancel_token = Some(cancel.clone());
        self.running = true;
        self.request_id = req_id.clone();
        self.output.clear();
        self.result = None;
        self.raw_trace = None;
        self.error.clear();

        let extra_fields =
            build_model_request_fields(model.effort.as_ref(), self.selected_effort.as_deref());
        let out = self.chat_rx.clone();
        let key_id = entry.id.clone();
        let api_key = entry.key.clone();
        let region = if entry.region.is_empty() {
            DEFAULT_REGION.to_string()
        } else {
            entry.region.clone()
        };
        let model_id = model.id.clone();
        let chunk_req_id = req_id.clone();

        spawn(async move {
            let res = stream_api_key_chat(
                &api_key,
                &region,
                &model_id,
                &text,
                extra_fields,
                move |delta| {
                    emit(AppEvent::KeyChatChunk(ChatTestChunk {
                        request_id: chunk_req_id.clone(),
                        delta: delta.to_string(),
                    }));
                },
                cancel,
            )
            .await;

            match res {
                Ok(data) => {
                    record_chat_test_result(&key_id, None);
                    *out.lock().unwrap() = Some((req_id, Ok(data)));
                }
                Err(err) => {
                    let cancelled = err
                        .trace
                        .attempts
                        .last()
                        .is_some_and(|a| a.outcome == "cancelled");
                    if !cancelled {
                        record_chat_test_result(&key_id, Some(&err.message));
                    }
                    *out.lock().unwrap() = Some((req_id, Err((err.message, err.trace))));
                }
            }
            repaint();
        });
    }

    fn cancel(&mut self) {
        if let Some(tok) = self.cancel_token.take() {
            tok.cancel();
        }
    }

    fn on_chunk(&mut self, chunk: &ChatTestChunk) {
        if self.open && self.running && chunk.request_id == self.request_id {
            self.output.push_str(&chunk.delta);
        }
    }

    fn poll_async(&mut self) {
        let models_msg = self.models_rx.lock().unwrap().take();
        if let Some((kid, res)) = models_msg {
            if kid == self.key_id {
                self.models_loading = false;
                match res {
                    Ok(list) if !list.is_empty() => {
                        let prev_id = self
                            .models
                            .get(self.selected_model_idx)
                            .map(|m| m.id.clone());
                        self.models = list;
                        self.selected_model_idx = prev_id
                            .and_then(|id| self.models.iter().position(|m| m.id == id))
                            .unwrap_or(0);
                        self.sync_effort_for_selected();
                    }
                    Ok(_) => self.models_error = "官方没有返回任何可用模型".to_string(),
                    Err(err) => self.models_error = err,
                }
            }
        }

        if let Some((rid, res)) = self.chat_rx.lock().unwrap().take() {
            if rid == self.request_id {
                self.running = false;
                self.cancel_token = None;
                match res {
                    Ok(data) => {
                        self.raw_trace = data.raw.clone();
                        self.result = Some(data);
                    }
                    Err((msg, trace)) => {
                        self.error = msg;
                        self.raw_trace = Some(trace);
                    }
                }
            }
        }
    }

    fn show(&mut self, ctx: &egui::Context, shared: &UiShared<'_>) {
        if !self.open {
            return;
        }
        self.poll_async();
        let palette = shared.palette;
        let (mask_key, _, _) = key_privacy_flags();
        let label = find_key(&self.key_id)
            .map(|e| mask_short_key(&e.key, mask_key))
            .unwrap_or_else(|| self.key_id.clone());

        let mut open = self.open;
        modal_window(ctx, "key_test_modal", "API Key 在线测活", 640.0, &mut open, |ui| {
            alert_box(ui, palette, palette.info, &format!("当前 API Key：{label}"), None);
            ui.add_space(10.0);

            if self.models_loading {
                ui.vertical_centered(|ui| {
                    ui.add_space(40.0);
                    ui.spinner();
                    ui.add_space(8.0);
                    ui.label(RichText::new("正在从 Kiro 官方拉取该 Key 可用的模型…").color(palette.text_muted));
                    ui.add_space(40.0);
                });
            } else if !self.models_error.is_empty() {
                alert_box(ui, palette, palette.danger, "模型列表拉取失败", Some(&self.models_error));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ant_button(
                            ui,
                            palette,
                            "重试",
                            BtnKind::Primary,
                            BtnSize::Middle,
                            Some(Icon::Refresh),
                        )
                        .clicked()
                        {
                            self.load_models();
                        }
                        if ant_button(ui, palette, "关闭", BtnKind::Default, BtnSize::Middle, None)
                            .clicked()
                        {
                            self.open = false;
                        }
                    });
                });
            } else {
                ui.label(strong(format!("模型（{}个）", self.models.len()), 13.5).color(palette.text_primary));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let cur_model = self.models.get(self.selected_model_idx);
                    let cur_text = cur_model
                        .map(|m| {
                            let name = m.name.as_deref().unwrap_or(&m.id);
                            if name == m.id {
                                m.id.clone()
                            } else {
                                format!("{name} ({})", m.id)
                            }
                        })
                        .unwrap_or_else(|| "选择模型".to_string());

                    ui.add_enabled_ui(!self.running, |ui| {
                        egui::ComboBox::from_id_salt("key_test_model_combo")
                            .selected_text(cur_text)
                            .width(340.0)
                            .show_ui(ui, |ui| {
                                let mut picked = None;
                                for (idx, m) in self.models.iter().enumerate() {
                                    let name = m.name.as_deref().unwrap_or(&m.id);
                                    let rate_txt = m
                                        .rate
                                        .map(|r| format!(" · {r}x"))
                                        .unwrap_or_default();
                                    let label = if name == m.id {
                                        format!("{}{rate_txt}", m.id)
                                    } else {
                                        format!("{name} ({}){rate_txt}", m.id)
                                    };
                                    if ui
                                        .selectable_label(idx == self.selected_model_idx, label)
                                        .clicked()
                                    {
                                        picked = Some(idx);
                                    }
                                }
                                if let Some(idx) = picked {
                                    self.selected_model_idx = idx;
                                    self.sync_effort_for_selected();
                                }
                            });

                        if let Some(eff) = self
                            .models
                            .get(self.selected_model_idx)
                            .and_then(|m| m.effort.clone())
                        {
                            let eff_text = self
                                .selected_effort
                                .clone()
                                .unwrap_or_else(|| "默认".to_string());
                            egui::ComboBox::from_id_salt("key_test_effort_combo")
                                .selected_text(format!("档位: {eff_text}"))
                                .width(130.0)
                                .show_ui(ui, |ui| {
                                    for opt in &eff.options {
                                        let is_def = eff.default.as_deref() == Some(opt.as_str());
                                        let lbl = if is_def {
                                            format!("{opt} (默认)")
                                        } else {
                                            opt.clone()
                                        };
                                        if ui
                                            .selectable_label(
                                                self.selected_effort.as_deref() == Some(opt.as_str()),
                                                lbl,
                                            )
                                            .clicked()
                                        {
                                            self.selected_effort = Some(opt.clone());
                                        }
                                    }
                                });
                        }
                    });

                    if ui
                        .add_enabled_ui(!self.running, |ui| {
                            ant_button(
                                ui,
                                palette,
                                "",
                                BtnKind::Default,
                                BtnSize::Middle,
                                Some(Icon::Refresh),
                            )
                        })
                        .inner
                        .on_hover_text("重新拉取模型列表")
                        .clicked()
                    {
                        self.load_models();
                    }
                });

                ui.add_space(10.0);
                ui.label(strong("发送内容", 13.5).color(palette.text_primary));
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .id_salt("key_test_prompt_scroll")
                    .max_height(120.0)
                    .show(ui, |ui| {
                        ui.add_enabled(
                            !self.running,
                            egui::TextEdit::multiline(&mut self.prompt)
                                .desired_width(f32::INFINITY)
                                .desired_rows(3),
                        );
                    });
                ui.add_space(10.0);

                // 响应结果面板
                Frame::new()
                    .fill(palette.bg_block)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(strong("响应结果", 13.5).color(palette.text_primary));
                            if self.running {
                                ui.spinner();
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if !self.running
                                        && self
                                            .raw_trace
                                            .as_ref()
                                            .is_some_and(|t| !t.attempts.is_empty())
                                    {
                                        if ant_button(
                                            ui,
                                            palette,
                                            "查看完整响应",
                                            BtnKind::Link,
                                            BtnSize::Small,
                                            None,
                                        )
                                        .clicked()
                                        {
                                            let last = self
                                                .raw_trace
                                                .as_ref()
                                                .map(|t| t.attempts.len().saturating_sub(1));
                                            self.raw_expanded_attempt = last;
                                            self.raw_revealed_auth.clear();
                                            self.raw_modal_open = true;
                                        }
                                    }
                                },
                            );
                        });
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("key_test_output_scroll")
                            .min_scrolled_height(90.0)
                            .max_height(210.0)
                            .stick_to_bottom(self.running)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                if !self.output.is_empty() {
                                    let display = if self.running {
                                        format!("{}▌", self.output)
                                    } else {
                                        self.output.clone()
                                    };
                                    ui.add(egui::Label::new(display).selectable(true).wrap());
                                } else if !self.running
                                    && self
                                        .raw_trace
                                        .as_ref()
                                        .is_some_and(|t| !t.attempts.is_empty())
                                {
                                    let attempts = &self.raw_trace.as_ref().unwrap().attempts;
                                    for (idx, att) in attempts.iter().enumerate() {
                                        let (tag, tag_col) = outcome_tag(&att.outcome);
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(
                                                strong(format!("第 {} 次", idx + 1), 12.5)
                                                    .color(palette.text_primary),
                                            );
                                            let _ = ant_tag(ui, palette, tag, tag_col);
                                            ui.label(endpoint_name(&att.url));
                                            if let Some(st) = att.status {
                                                ui.label(
                                                    RichText::new(format!("HTTP {st}"))
                                                        .monospace()
                                                        .color(palette.text_muted),
                                                );
                                            }
                                            ui.label(
                                                RichText::new(format!("{}ms", att.duration_ms))
                                                    .monospace()
                                                    .color(palette.text_muted),
                                            );
                                            if ant_button(
                                                ui,
                                                palette,
                                                "详情",
                                                BtnKind::Link,
                                                BtnSize::Small,
                                                None,
                                            )
                                            .clicked()
                                            {
                                                self.raw_expanded_attempt = Some(idx);
                                                self.raw_revealed_auth.clear();
                                                self.raw_modal_open = true;
                                            }
                                        });
                                        if let Some(ref err) = att.error {
                                            ui.label(
                                                RichText::new(err)
                                                    .size(11.5)
                                                    .color(palette.danger),
                                            );
                                        }
                                    }
                                } else {
                                    let hint = if self.running {
                                        "等待模型返回…"
                                    } else {
                                        "点击“开始测试”后，这里会实时显示流式回复"
                                    };
                                    ui.label(RichText::new(hint).color(palette.text_muted));
                                }
                            });
                    });

                if let Some(ref res) = self.result {
                    ui.add_space(10.0);
                    let mut parts = vec![
                        format!("API Key 可用：{}", res.endpoint),
                        format!("首字 {} ms", res.first_byte_ms),
                        format!("总耗时 {} ms", res.total_ms),
                        format!("共 {} 字", res.text.chars().count()),
                    ];
                    if let Some(tc) = res.thinking_chars.filter(|&c| c > 0) {
                        parts.push(format!("思考 {tc} 字"));
                    }
                    alert_box(ui, palette, palette.success, &parts.join(" · "), None);
                } else if !self.error.is_empty()
                    && self
                        .raw_trace
                        .as_ref()
                        .map_or(true, |t| t.attempts.is_empty())
                {
                    ui.add_space(10.0);
                    alert_box(ui, palette, palette.danger, &self.error, None);
                }

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.running {
                            if solid_danger_button(
                                ui,
                                palette,
                                "中止",
                                BtnSize::Middle,
                                Some(KeyGlyph::Stop),
                            )
                            .clicked()
                            {
                                self.cancel();
                            }
                        } else {
                            let ready = !self.models.is_empty();
                            if ui
                                .add_enabled_ui(ready, |ui| {
                                    glyph_button(
                                        ui,
                                        palette,
                                        "开始测试",
                                        BtnKind::Primary,
                                        BtnSize::Middle,
                                        Some(KeyGlyph::Play),
                                        None,
                                    )
                                })
                                .inner
                                .clicked()
                            {
                                self.start_test();
                            }
                        }
                        if ant_button(ui, palette, "关闭", BtnKind::Default, BtnSize::Middle, None)
                            .clicked()
                        {
                            if self.running {
                                self.cancel();
                            }
                            self.open = false;
                        }
                    });
                });
            }
        });

        if !open {
            if self.running {
                self.cancel();
            }
            self.open = false;
        }

        self.show_raw_trace_modal(ctx, palette);
    }

    fn show_raw_trace_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        if !self.raw_modal_open {
            return;
        }
        let Some(trace) = self.raw_trace.clone() else {
            self.raw_modal_open = false;
            return;
        };
        let mut open = self.raw_modal_open;
        modal_window(ctx, "key_test_raw_modal", "官方完整返回", 820.0, &mut open, |ui| {
            let summary = if let Some(last) = trace.attempts.last() {
                let lead = if trace.attempts.len() > 1 {
                    format!("共 {} 次请求，", trace.attempts.len())
                } else {
                    String::new()
                };
                match last.outcome.as_str() {
                    "success" => format!("{lead}最后一次成功"),
                    "cancelled" => format!("{lead}最后一次被中止"),
                    _ => format!(
                        "{lead}最后一次失败：{}",
                        last.error.as_deref().unwrap_or("未知原因")
                    ),
                }
            } else {
                String::new()
            };
            ui.label(RichText::new(summary).color(palette.text_muted));
            ui.add_space(6.0);

            egui::ScrollArea::vertical()
                .id_salt("key_raw_trace_scroll")
                .max_height(460.0)
                .show(ui, |ui| {
                    for (idx, att) in trace.attempts.iter().enumerate() {
                        let default_open = self.raw_expanded_attempt == Some(idx);
                        let (tag, col) = outcome_badge(&att.outcome, palette);
                        let hdr = format!(
                            "第 {} 次 · {} · {} · {} · {}ms",
                            idx + 1,
                            tag,
                            endpoint_name(&att.url),
                            att.status
                                .map(|s| format!("HTTP {s}"))
                                .unwrap_or_else(|| "无响应".to_string()),
                            att.duration_ms
                        );
                        egui::CollapsingHeader::new(strong(hdr, 13.0).color(col))
                            .id_salt(("key_raw_att", idx))
                            .default_open(default_open)
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(format!("POST {}", att.url))
                                        .monospace()
                                        .size(11.5)
                                        .color(palette.text_muted),
                                );
                                if let Some(ref err) = att.error {
                                    if att.outcome != "success" {
                                        alert_box(
                                            ui,
                                            palette,
                                            if att.outcome == "cancelled" {
                                                palette.info
                                            } else {
                                                palette.danger
                                            },
                                            err,
                                            None,
                                        );
                                    }
                                }
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(strong("请求头", 13.0).color(palette.text_primary));
                                    let revealed = self.raw_revealed_auth.contains(&idx);
                                    if ant_button(
                                        ui,
                                        palette,
                                        if revealed {
                                            "隐藏 Authorization"
                                        } else {
                                            "显示完整 Authorization"
                                        },
                                        BtnKind::Link,
                                        BtnSize::Small,
                                        None,
                                    )
                                    .clicked()
                                    {
                                        if revealed {
                                            self.raw_revealed_auth.remove(&idx);
                                        } else {
                                            self.raw_revealed_auth.insert(idx);
                                        }
                                    }
                                });
                                let revealed = self.raw_revealed_auth.contains(&idx);
                                Frame::new()
                                    .fill(palette.bg_block)
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::same(8))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        if att.request_headers.is_empty() {
                                            ui.label("（无）");
                                        } else {
                                            let mut keys: Vec<&String> =
                                                att.request_headers.keys().collect();
                                            keys.sort();
                                            for k in keys {
                                                let v = &att.request_headers[k];
                                                let shown_v = if k.eq_ignore_ascii_case("authorization")
                                                    && !revealed
                                                {
                                                    mask_auth_header(v)
                                                } else {
                                                    v.clone()
                                                };
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(format!("{k}: {shown_v}"))
                                                            .monospace()
                                                            .size(11.5),
                                                    )
                                                    .selectable(true)
                                                    .wrap(),
                                                );
                                            }
                                        }
                                    });

                                if att.status.is_none() {
                                    ui.label(
                                        RichText::new("没有收到官方的响应（网络错误、超时，或在响应前就中止了），以上是本地的错误信息。")
                                            .size(11.5)
                                            .color(palette.text_muted),
                                    );
                                } else {
                                    ui.add_space(6.0);
                                    ui.label(strong("响应头", 13.0).color(palette.text_primary));
                                    let mut rkeys: Vec<&String> = att.headers.keys().collect();
                                    rkeys.sort();
                                    let hdr_txt = if rkeys.is_empty() {
                                        "（无）".to_string()
                                    } else {
                                        rkeys
                                            .into_iter()
                                            .map(|k| format!("{k}: {}", att.headers[k]))
                                            .collect::<Vec<_>>()
                                            .join("\n")
                                    };
                                    Frame::new()
                                        .fill(palette.bg_block)
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::same(8))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(hdr_txt).monospace().size(11.5),
                                                )
                                                .selectable(true)
                                                .wrap(),
                                            );
                                        });

                                    if let Some(ref body) = att.body {
                                        ui.add_space(6.0);
                                        ui.label(strong("响应体", 13.0).color(palette.text_primary));
                                        let pretty = serde_json::from_str::<Value>(body)
                                            .and_then(|v| serde_json::to_string_pretty(&v))
                                            .unwrap_or_else(|_| body.clone());
                                        Frame::new()
                                            .fill(palette.bg_block)
                                            .corner_radius(CornerRadius::same(6))
                                            .inner_margin(Margin::same(8))
                                            .show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(if pretty.is_empty() {
                                                            "（空）".to_string()
                                                        } else {
                                                            pretty
                                                        })
                                                        .monospace()
                                                        .size(11.5),
                                                    )
                                                    .selectable(true)
                                                    .wrap(),
                                                );
                                            });
                                    } else {
                                        ui.add_space(6.0);
                                        let can_fold = att
                                            .frames
                                            .iter()
                                            .filter(|f| f.frame_type == "assistantResponseEvent")
                                            .count()
                                            > 3;
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(
                                                strong(
                                                    format!(
                                                        "事件帧（共 {} 帧{}）",
                                                        att.frames.len(),
                                                        if att.truncated { "，已截断" } else { "" }
                                                    ),
                                                    13.0,
                                                )
                                                .color(palette.text_primary),
                                            );
                                            if !att.frames.is_empty() {
                                                if can_fold
                                                    && chip_toggle(
                                                        ui,
                                                        palette,
                                                        "精简（前3帧文本）",
                                                        self.raw_view == TraceFrameView::Brief,
                                                    )
                                                    .clicked()
                                                {
                                                    self.raw_view = TraceFrameView::Brief;
                                                }
                                                if chip_toggle(
                                                    ui,
                                                    palette,
                                                    "全部事件帧",
                                                    self.raw_view == TraceFrameView::All,
                                                )
                                                .clicked()
                                                {
                                                    self.raw_view = TraceFrameView::All;
                                                }
                                                if chip_toggle(
                                                    ui,
                                                    palette,
                                                    "JSON",
                                                    self.raw_view == TraceFrameView::Json,
                                                )
                                                .clicked()
                                                {
                                                    self.raw_view = TraceFrameView::Json;
                                                }
                                            }
                                        });
                                        if !att.frames.is_empty() {
                                            let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
                                            for f in &att.frames {
                                                *counts.entry(&f.frame_type).or_insert(0) += 1;
                                            }
                                            ui.horizontal_wrapped(|ui| {
                                                for (k, n) in counts {
                                                    let _ = ant_tag(
                                                        ui,
                                                        palette,
                                                        &format!("{k} × {n}"),
                                                        TagColor::Processing,
                                                    );
                                                }
                                            });
                                            let effective_view =
                                                if self.raw_view == TraceFrameView::Brief && !can_fold
                                                {
                                                    TraceFrameView::All
                                                } else {
                                                    self.raw_view
                                                };
                                            let frame_text = match effective_view {
                                                TraceFrameView::Json => {
                                                    serde_json::to_string_pretty(&att.frames)
                                                        .unwrap_or_default()
                                                }
                                                TraceFrameView::All => att
                                                    .frames
                                                    .iter()
                                                    .enumerate()
                                                    .map(|(i, f)| {
                                                        format!(
                                                            "#{} [{}] {}",
                                                            i + 1,
                                                            f.frame_type,
                                                            f.payload
                                                        )
                                                    })
                                                    .collect::<Vec<_>>()
                                                    .join("\n"),
                                                TraceFrameView::Brief => format_brief_frames(att),
                                            };
                                            Frame::new()
                                                .fill(palette.bg_block)
                                                .corner_radius(CornerRadius::same(6))
                                                .inner_margin(Margin::same(8))
                                                .show(ui, |ui| {
                                                    ui.set_width(ui.available_width());
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(frame_text)
                                                                .monospace()
                                                                .size(11.0),
                                                        )
                                                        .selectable(true)
                                                        .wrap(),
                                                    );
                                                });
                                        }
                                    }
                                }
                            });
                        ui.add_space(4.0);
                    }
                });

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ant_button(ui, palette, "关闭", BtnKind::Primary, BtnSize::Middle, None)
                        .clicked()
                    {
                        self.raw_modal_open = false;
                    }
                    if ant_button(
                        ui,
                        palette,
                        "复制完整 JSON",
                        BtnKind::Default,
                        BtnSize::Middle,
                        Some(Icon::Copy),
                    )
                    .clicked()
                    {
                        let safe_attempts: Vec<ChatRawAttempt> = trace
                            .attempts
                            .iter()
                            .enumerate()
                            .map(|(i, att)| {
                                if self.raw_revealed_auth.contains(&i) {
                                    att.clone()
                                } else {
                                    let mut cloned = att.clone();
                                    for (k, v) in cloned.request_headers.iter_mut() {
                                        if k.eq_ignore_ascii_case("authorization") {
                                            *v = mask_auth_header(v);
                                        }
                                    }
                                    cloned
                                }
                            })
                            .collect();
                        let safe = ChatRawTrace {
                            attempts: safe_attempts,
                        };
                        let json = serde_json::to_string_pretty(&safe).unwrap_or_default();
                        match copy_to_clipboard(&json) {
                            Ok(()) => toast("success", "完整响应已复制（JSON）"),
                            Err(e) => toast("error", e),
                        }
                    }
                });
            });
        });
        self.raw_modal_open = open && self.raw_modal_open;
    }
}

fn outcome_badge(outcome: &str, palette: &ThemePalette) -> (&'static str, Color32) {
    match outcome {
        "success" => ("成功", palette.success),
        "cancelled" => ("已中止", palette.text_muted),
        _ => ("失败", palette.danger),
    }
}

fn outcome_tag(outcome: &str) -> (&'static str, TagColor) {
    match outcome {
        "success" => ("成功", TagColor::Success),
        "cancelled" => ("已中止", TagColor::Default),
        _ => ("失败", TagColor::Error),
    }
}

fn mask_auth_header(value: &str) -> String {
    let (scheme, token) = if let Some(rest) = value.strip_prefix("Bearer ") {
        ("Bearer ", rest)
    } else if let Some(rest) = value.strip_prefix("bearer ") {
        ("bearer ", rest)
    } else {
        ("", value)
    };
    let chars: Vec<char> = token.chars().collect();
    if chars.len() > 8 {
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{scheme}****{tail}")
    } else {
        format!("{scheme}****")
    }
}

fn format_brief_frames(att: &ChatRawAttempt) -> String {
    let text_count = att
        .frames
        .iter()
        .filter(|f| f.frame_type == "assistantResponseEvent")
        .count();
    let mut lines = Vec::new();
    let mut shown = 0usize;
    let mut skipped = false;
    for (i, f) in att.frames.iter().enumerate() {
        if f.frame_type == "assistantResponseEvent" && shown >= 3 {
            if !skipped {
                skipped = true;
                let mut keys: Vec<String> = Vec::new();
                for g in &att.frames {
                    if g.frame_type == "assistantResponseEvent" {
                        if let Some(obj) = g.payload.as_object() {
                            for k in obj.keys() {
                                if !keys.contains(k) {
                                    keys.push(k.clone());
                                }
                            }
                        }
                    }
                }
                lines.push(format!(
                    "… 省略其余 {} 帧 assistantResponseEvent（出现字段：{}）",
                    text_count.saturating_sub(3),
                    if keys.is_empty() {
                        "无".to_string()
                    } else {
                        keys.join("、")
                    }
                ));
            }
            continue;
        }
        if f.frame_type == "assistantResponseEvent" {
            shown += 1;
        }
        lines.push(format!("#{} [{}] {}", i + 1, f.frame_type, f.payload));
    }
    lines.join("\n")
}

// ============ 5. 批量测活 ============

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatchProbeStatus {
    Pending,
    Testing,
    Ok,
    Fail,
}

#[derive(Clone)]
struct BatchProbeRow {
    id: String,
    key: String,
    region: String,
    note: Option<String>,
    status: BatchProbeStatus,
    detail: String,
}

#[derive(Default)]
struct BatchTestState {
    open: bool,
    rows: Arc<Mutex<Vec<BatchProbeRow>>>,
    running: Arc<Mutex<bool>>,
    cancel: Option<CancellationToken>,
}

impl BatchTestState {
    fn open(&mut self, ids: Vec<String>) {
        if let Some(tok) = self.cancel.take() {
            tok.cancel();
        }
        *self.running.lock().unwrap() = false;
        let data = get_key_data_arc();
        let target_rows: Vec<BatchProbeRow> = if ids.is_empty() {
            data.keys
                .iter()
                .filter(|k| !is_key_trashed(k))
                .cloned()
                .collect::<Vec<_>>()
        } else {
            let map: HashMap<String, KeyEntry> = data
                .keys
                .iter()
                .map(|k| (k.id.clone(), k.clone()))
                .collect();
            ids.iter().filter_map(|id| map.get(id).cloned()).collect()
        }
        .into_iter()
        .map(|k| BatchProbeRow {
            id: k.id,
            key: k.key,
            region: k.region,
            note: k.note,
            status: BatchProbeStatus::Pending,
            detail: String::new(),
        })
        .collect();

        *self.rows.lock().unwrap() = target_rows;
        self.open = true;
    }

    fn start(&mut self) {
        if *self.running.lock().unwrap() {
            return;
        }
        {
            let mut rows = self.rows.lock().unwrap();
            if rows.is_empty() {
                return;
            }
            for r in rows.iter_mut() {
                r.status = BatchProbeStatus::Pending;
                r.detail.clear();
            }
        }
        let cancel = CancellationToken::new();
        self.cancel = Some(cancel.clone());
        *self.running.lock().unwrap() = true;
        let rows_arc = self.rows.clone();
        let running_arc = self.running.clone();
        let conc = get_settings().batch_concurrency.clamp(1, 20) as usize;

        spawn(async move {
            let len = rows_arc.lock().unwrap().len();
            let sem = Arc::new(Semaphore::new(conc));
            let mut handles = Vec::with_capacity(len);
            for idx in 0..len {
                let permit = sem.clone().acquire_owned().await;
                let cancel_item = cancel.clone();
                let r_arc = rows_arc.clone();
                handles.push(spawn(async move {
                    let _permit = permit;
                    if cancel_item.is_cancelled() {
                        return;
                    }
                    let (id, key, region) = {
                        let mut rows = r_arc.lock().unwrap();
                        rows[idx].status = BatchProbeStatus::Testing;
                        (
                            rows[idx].id.clone(),
                            rows[idx].key.clone(),
                            if rows[idx].region.is_empty() {
                                DEFAULT_REGION.to_string()
                            } else {
                                rows[idx].region.clone()
                            },
                        )
                    };
                    repaint();

                    let res = stream_api_key_chat(
                        &key,
                        &region,
                        "auto",
                        "请回复 ok",
                        None,
                        |_| {},
                        cancel_item.clone(),
                    )
                    .await;

                    if cancel_item.is_cancelled() {
                        let mut rows = r_arc.lock().unwrap();
                        rows[idx].status = BatchProbeStatus::Pending;
                        rows[idx].detail.clear();
                        return;
                    }

                    let mut rows = r_arc.lock().unwrap();
                    match res {
                        Ok(data) => {
                            rows[idx].status = BatchProbeStatus::Ok;
                            rows[idx].detail = format!("{} ms", data.total_ms);
                            drop(rows);
                            record_chat_test_result(&id, None);
                        }
                        Err(err) => {
                            rows[idx].status = BatchProbeStatus::Fail;
                            rows[idx].detail = err.message.clone();
                            drop(rows);
                            record_chat_test_result(&id, Some(&err.message));
                        }
                    }
                    repaint();
                }));
            }
            for h in handles {
                let _ = h.await;
            }
            *running_arc.lock().unwrap() = false;
            repaint();
        });
    }

    fn abort(&mut self) {
        if let Some(tok) = self.cancel.take() {
            tok.cancel();
        }
    }

    fn show(&mut self, ctx: &egui::Context, shared: &UiShared<'_>) {
        if !self.open {
            return;
        }
        let palette = shared.palette;
        let (mask_key, _, mask_note) = key_privacy_flags();
        let running = *self.running.lock().unwrap();
        let rows = self.rows.lock().unwrap().clone();
        let total = rows.len();
        let ok_cnt = rows
            .iter()
            .filter(|r| r.status == BatchProbeStatus::Ok)
            .count();
        let fail_cnt = rows
            .iter()
            .filter(|r| r.status == BatchProbeStatus::Fail)
            .count();
        let pending_cnt = rows
            .iter()
            .filter(|r| r.status == BatchProbeStatus::Pending)
            .count();
        let finished = !running && pending_cnt == 0 && total > 0;

        let mut open = self.open;
        modal_window(ctx, "key_batch_test_modal", "API Key 批量测活", 700.0, &mut open, |ui| {
            alert_box(
                ui,
                palette,
                palette.warning,
                "批量测活会对每个 Key 发起一次真实对话，可能消耗额度",
                Some("额度只会被真正可用的 Key 消耗（每个计一次请求，提示词已压到最短）；已失效或被封禁的 Key 会被上游直接拒绝，不产生消耗。为避免被判为异常活动，按列表顺序逐个测试。"),
            );
            ui.add_space(8.0);

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(format!("共 {total} 个")).size(12.5).color(palette.text_muted));
                if ok_cnt > 0 {
                    let _ = ant_tag(ui, palette, &format!("可用 {ok_cnt}"), TagColor::Success);
                }
                if fail_cnt > 0 {
                    let _ = ant_tag(ui, palette, &format!("失败 {fail_cnt}"), TagColor::Error);
                }
                if pending_cnt > 0 {
                    let _ = ant_tag(ui, palette, &format!("未测 {pending_cnt}"), TagColor::Default);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if running {
                        ui.label(
                            RichText::new(format!("正在测活 {}/{total}", total - pending_cnt))
                                .size(12.5)
                                .color(palette.primary),
                        );
                    } else if finished {
                        ui.label(RichText::new("已完成").size(12.5).color(palette.success));
                    }
                });
            });
            ui.add_space(8.0);

            egui::ScrollArea::vertical()
                .id_salt("key_batch_test_scroll")
                .max_height(330.0)
                .show(ui, |ui| {
                    if rows.is_empty() {
                        ui.label(RichText::new("还没有添加 API Key").color(palette.text_muted));
                    }
                    for r in &rows {
                        let border = match r.status {
                            BatchProbeStatus::Testing => Stroke::new(1.0, palette.primary),
                            BatchProbeStatus::Ok => Stroke::new(1.0, mix_color(palette.border, palette.success, 0.4)),
                            BatchProbeStatus::Fail => Stroke::new(1.0, mix_color(palette.border, palette.danger, 0.4)),
                            BatchProbeStatus::Pending => Stroke::new(1.0, palette.border_secondary),
                        };
                        Frame::new()
                            .fill(palette.bg_block)
                            .stroke(border)
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(12, 9))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new(mask_short_key(&r.key, mask_key))
                                                .monospace()
                                                .size(12.5)
                                                .color(palette.text_primary),
                                        );
                                        let n = display_note(r.note.as_deref(), mask_note);
                                        if !n.is_empty() {
                                            ui.label(
                                                RichText::new(n)
                                                    .size(12.0)
                                                    .color(palette.text_muted),
                                            );
                                        }
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| match r.status {
                                            BatchProbeStatus::Pending => {
                                                ui.label(
                                                    RichText::new("等待测活")
                                                        .size(12.0)
                                                        .color(palette.text_muted),
                                                );
                                            }
                                            BatchProbeStatus::Testing => {
                                                ui.label(
                                                    RichText::new("测活中")
                                                        .size(12.0)
                                                        .color(palette.primary),
                                                );
                                                ui.spinner();
                                            }
                                            BatchProbeStatus::Ok => {
                                                ui.label(
                                                    RichText::new(&r.detail)
                                                        .size(12.0)
                                                        .color(palette.text_muted),
                                                );
                                                ui.label(
                                                    RichText::new("可用")
                                                        .size(12.0)
                                                        .color(palette.success),
                                                );
                                                let (ir, _) = ui.allocate_exact_size(
                                                    Vec2::splat(13.0),
                                                    Sense::hover(),
                                                );
                                                paint_icon(
                                                    ui.painter(),
                                                    ir,
                                                    Icon::Check,
                                                    palette.success,
                                                );
                                            }
                                            BatchProbeStatus::Fail => {
                                                ui.label(
                                                    RichText::new(&r.detail)
                                                        .size(12.0)
                                                        .color(palette.danger),
                                                )
                                                .on_hover_text(&r.detail);
                                            }
                                        },
                                    );
                                });
                            });
                        ui.add_space(6.0);
                    }
                });

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let _ = batch_concurrency_stepper(ui, palette, running);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if running {
                        if solid_danger_button(
                            ui,
                            palette,
                            &tr("keysUi.abort", "中止"),
                            BtnSize::Middle,
                            Some(KeyGlyph::Stop),
                        )
                        .clicked()
                        {
                            self.abort();
                        }
                    } else if ui
                        .add_enabled_ui(total > 0, |ui| {
                            ant_button(
                                ui,
                                palette,
                                &if finished {
                                    tr("keysUi.batchTestRestart", "重新测活")
                                } else {
                                    tr("keysUi.batchTestStart", "开始测活")
                                },
                                BtnKind::Primary,
                                BtnSize::Middle,
                                Some(Icon::Zap),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        self.start();
                    }
                    if ant_button(
                        ui,
                        palette,
                        &tr("common.close", "关闭"),
                        BtnKind::Default,
                        BtnSize::Middle,
                        None,
                    )
                    .clicked()
                    {
                        if running {
                            self.abort();
                        }
                        self.open = false;
                    }
                });
            });
        });

        if !open {
            if running {
                self.abort();
            }
            self.open = false;
        }
    }
}

// ============ 6. 批量获取模型 ============

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatchModelRowState {
    Pending,
    Running,
    Ok,
    Fail,
}

#[derive(Clone)]
struct BatchModelRow {
    entry: KeyEntry,
    state: BatchModelRowState,
    models: Vec<String>,
    error: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ModelCountFilter {
    All,
    Fail,
    Count(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelDownloadKind {
    Txt,
    Xlsx,
}

struct BatchModelsState {
    open: bool,
    rows: Arc<Mutex<Vec<BatchModelRow>>>,
    running: Arc<Mutex<bool>>,
    started: bool,
    cancel: Option<CancellationToken>,
    filter: ModelCountFilter,

    export_modal: ExportApiKeysModalState,
    download_kind: Option<ModelDownloadKind>,
    field_key: bool,
    field_email: bool,
    field_count: bool,
    field_models: bool,
    download_busy: bool,
    download_done: Arc<Mutex<Option<Result<(bool, usize), String>>>>,
}

impl Default for BatchModelsState {
    fn default() -> Self {
        Self {
            open: false,
            rows: Arc::new(Mutex::new(Vec::new())),
            running: Arc::new(Mutex::new(false)),
            started: false,
            cancel: None,
            filter: ModelCountFilter::All,
            export_modal: ExportApiKeysModalState::default(),
            download_kind: None,
            field_key: true,
            field_email: true,
            field_count: true,
            field_models: true,
            download_busy: false,
            download_done: Arc::new(Mutex::new(None)),
        }
    }
}

impl BatchModelsState {
    fn open(&mut self, ids: Vec<String>) {
        if let Some(tok) = self.cancel.take() {
            tok.cancel();
        }
        *self.running.lock().unwrap() = false;
        let data = get_key_data_arc();
        let target_entries: Vec<KeyEntry> = if ids.is_empty() {
            data.keys
                .iter()
                .filter(|k| !is_key_trashed(k))
                .cloned()
                .collect()
        } else {
            let map: HashMap<String, KeyEntry> = data
                .keys
                .iter()
                .map(|k| (k.id.clone(), k.clone()))
                .collect();
            ids.iter().filter_map(|id| map.get(id).cloned()).collect()
        };
        let list = target_entries
            .into_iter()
            .map(|entry| BatchModelRow {
                entry,
                state: BatchModelRowState::Pending,
                models: Vec::new(),
                error: String::new(),
            })
            .collect();
        *self.rows.lock().unwrap() = list;
        self.started = false;
        self.filter = ModelCountFilter::All;
        self.download_kind = None;
        self.export_modal.open = false;
        self.open = true;
    }

    fn start(&mut self, retry_only_failed: bool, restart_all: bool) {
        if *self.running.lock().unwrap() {
            return;
        }
        {
            let mut rows = self.rows.lock().unwrap();
            if rows.is_empty() {
                return;
            }
            if restart_all {
                for r in rows.iter_mut() {
                    r.state = BatchModelRowState::Pending;
                    r.models.clear();
                    r.error.clear();
                }
            } else if retry_only_failed {
                for r in rows.iter_mut() {
                    if r.state == BatchModelRowState::Fail {
                        r.state = BatchModelRowState::Pending;
                        r.error.clear();
                    }
                }
            }
        }
        self.started = true;
        let cancel = CancellationToken::new();
        self.cancel = Some(cancel.clone());
        *self.running.lock().unwrap() = true;
        let rows_arc = self.rows.clone();
        let running_arc = self.running.clone();
        let conc = get_settings().batch_concurrency.clamp(1, 20) as usize;

        spawn(async move {
            let len = rows_arc.lock().unwrap().len();
            let sem = Arc::new(Semaphore::new(conc));
            let mut handles = Vec::with_capacity(len);
            for idx in 0..len {
                let permit = sem.clone().acquire_owned().await;
                let cancel_item = cancel.clone();
                let r_arc = rows_arc.clone();
                handles.push(spawn(async move {
                    let _permit = permit;
                    if cancel_item.is_cancelled() {
                        return;
                    }
                    let id = {
                        let mut rows = r_arc.lock().unwrap();
                        if rows[idx].state == BatchModelRowState::Ok {
                            return;
                        }
                        rows[idx].state = BatchModelRowState::Running;
                        rows[idx].entry.id.clone()
                    };
                    repaint();

                    let res = list_key_model_details(&id).await;
                    if cancel_item.is_cancelled() {
                        let mut rows = r_arc.lock().unwrap();
                        if rows[idx].state == BatchModelRowState::Running {
                            rows[idx].state = BatchModelRowState::Pending;
                        }
                        return;
                    }
                    let mut rows = r_arc.lock().unwrap();
                    match res {
                        Ok(list) if !list.is_empty() => {
                            rows[idx].state = BatchModelRowState::Ok;
                            rows[idx].models = list.into_iter().map(|m| m.model_id).collect();
                            rows[idx].error.clear();
                        }
                        Ok(_) => {
                            rows[idx].state = BatchModelRowState::Fail;
                            rows[idx].error = "官方没有返回任何可用模型".to_string();
                        }
                        Err(e) => {
                            rows[idx].state = BatchModelRowState::Fail;
                            rows[idx].error = e;
                        }
                    }
                    repaint();
                }));
            }
            for h in handles {
                let _ = h.await;
            }
            *running_arc.lock().unwrap() = false;
            repaint();
        });
    }

    fn abort(&mut self) {
        if let Some(tok) = self.cancel.take() {
            tok.cancel();
        }
    }

    fn show(&mut self, ctx: &egui::Context, shared: &UiShared<'_>) {
        if !self.open {
            return;
        }
        if let Some(res) = self.download_done.lock().unwrap().take() {
            self.download_busy = false;
            match res {
                Ok((true, count)) => {
                    toast("success", format!("已导出 {count} 个 Key 的模型列表"));
                    self.download_kind = None;
                }
                Ok((false, _)) => self.download_kind = None,
                Err(e) => toast("error", e),
            }
        }

        let palette = shared.palette;
        let (mask_key, mask_email, _) = key_privacy_flags();
        let running = *self.running.lock().unwrap();
        let rows = self.rows.lock().unwrap().clone();
        let total = rows.len();
        let ok_cnt = rows
            .iter()
            .filter(|r| r.state == BatchModelRowState::Ok)
            .count();
        let fail_cnt = rows
            .iter()
            .filter(|r| r.state == BatchModelRowState::Fail)
            .count();
        let pending_cnt = rows
            .iter()
            .filter(|r| {
                matches!(
                    r.state,
                    BatchModelRowState::Pending | BatchModelRowState::Running
                )
            })
            .count();

        let mut count_groups: BTreeMap<usize, usize> = BTreeMap::new();
        for r in &rows {
            if r.state == BatchModelRowState::Ok {
                *count_groups.entry(r.models.len()).or_insert(0) += 1;
            }
        }
        // 如果所选计数档位已不存在则回退全部
        let effective_filter = match &self.filter {
            ModelCountFilter::Fail if fail_cnt == 0 => ModelCountFilter::All,
            ModelCountFilter::Count(n) if !count_groups.contains_key(n) => ModelCountFilter::All,
            other => other.clone(),
        };
        let visible: Vec<&BatchModelRow> = rows
            .iter()
            .filter(|r| match effective_filter {
                ModelCountFilter::All => true,
                ModelCountFilter::Fail => r.state == BatchModelRowState::Fail,
                ModelCountFilter::Count(n) => {
                    r.state == BatchModelRowState::Ok && r.models.len() == n
                }
            })
            .collect();
        let downloadable: Vec<&BatchModelRow> = visible
            .iter()
            .copied()
            .filter(|r| r.state == BatchModelRowState::Ok)
            .collect();

        let mut open = self.open;
        modal_window(ctx, "key_batch_models_modal", "批量获取模型", 840.0, &mut open, |ui| {
            alert_box(
                ui,
                palette,
                palette.info,
                &tr(
                    "keysUi.modelsAlert",
                    "按列表顺序逐个查询每个 API Key 可用的模型，单个失败不影响后续。不同订阅档位能用的模型可能不同。",
                ),
                None,
            );
            ui.add_space(8.0);

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(format!("共 {total} 个 Key")).size(12.5).color(palette.text_muted));
                if ok_cnt > 0 {
                    let _ = ant_tag(ui, palette, &format!("成功 {ok_cnt}"), TagColor::Success);
                }
                if fail_cnt > 0 {
                    let _ = ant_tag(ui, palette, &format!("失败 {fail_cnt}"), TagColor::Error);
                }
                if pending_cnt > 0 {
                    let _ = ant_tag(ui, palette, &format!("未获取 {pending_cnt}"), TagColor::Default);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if running {
                        ui.label(
                            RichText::new(format!("正在获取 {}/{total}", ok_cnt + fail_cnt + 1))
                                .size(12.5)
                                .color(palette.primary),
                        );
                    }
                });
            });

            if !count_groups.is_empty() || fail_cnt > 0 {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("按模型数量").size(12.5).color(palette.text_muted));
                    if chip_toggle(
                        ui,
                        palette,
                        &format!("全部（{total}）"),
                        effective_filter == ModelCountFilter::All,
                    )
                    .clicked()
                    {
                        self.filter = ModelCountFilter::All;
                    }
                    for (n, cnt) in &count_groups {
                        if chip_toggle(
                            ui,
                            palette,
                            &format!("{n} 个模型（{cnt}）"),
                            effective_filter == ModelCountFilter::Count(*n),
                        )
                        .clicked()
                        {
                            self.filter = ModelCountFilter::Count(*n);
                        }
                    }
                    if fail_cnt > 0
                        && chip_toggle(
                            ui,
                            palette,
                            &format!("获取失败（{fail_cnt}）"),
                            effective_filter == ModelCountFilter::Fail,
                        )
                        .clicked()
                    {
                        self.filter = ModelCountFilter::Fail;
                    }
                });
            }

            ui.add_space(8.0);
            egui::ScrollArea::vertical()
                .id_salt("key_batch_models_scroll")
                .max_height(350.0)
                .show(ui, |ui| {
                    if visible.is_empty() {
                        ui.label(RichText::new("这一档下没有 API Key").color(palette.text_muted));
                    }
                    for r in &visible {
                        let border = match r.state {
                            BatchModelRowState::Running => Stroke::new(1.0, palette.primary),
                            BatchModelRowState::Ok => Stroke::new(1.0, mix_color(palette.border, palette.success, 0.4)),
                            BatchModelRowState::Fail => Stroke::new(1.0, mix_color(palette.border, palette.danger, 0.4)),
                            BatchModelRowState::Pending => Stroke::new(1.0, palette.border_secondary),
                        };
                        Frame::new()
                            .fill(palette.bg_block)
                            .stroke(border)
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(12, 9))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal_wrapped(|ui| {
                                    let k_lbl = display_key(&r.entry.key, mask_key);
                                    let k_resp = ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(k_lbl)
                                                    .monospace()
                                                    .size(13.0)
                                                    .color(palette.text_primary),
                                            )
                                            .frame(false),
                                        )
                                        .on_hover_text("点击复制完整 API Key");
                                    if k_resp.clicked() {
                                        match copy_to_clipboard(&r.entry.key) {
                                            Ok(()) => toast("success", "已复制 API Key"),
                                            Err(e) => toast("error", e),
                                        }
                                    }
                                    let e_lbl = r
                                        .entry
                                        .email
                                        .as_deref()
                                        .filter(|s| !s.is_empty())
                                        .map(|e| display_email(e, mask_email))
                                        .unwrap_or_else(|| "-".to_string());
                                    ui.label(RichText::new(e_lbl).size(12.0).color(palette.text_muted));
                                    if let Some(ref sub) = r.entry.subscription {
                                        let tier = crate::types::normalize_subscription_type(sub);
                                        let _ = ant_tag(ui, palette, sub, sub_tag_color(&tier));
                                    }

                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| match r.state {
                                            BatchModelRowState::Pending => {
                                                ui.label(
                                                    RichText::new("等待获取")
                                                        .size(12.0)
                                                        .color(palette.text_muted),
                                                );
                                            }
                                            BatchModelRowState::Running => {
                                                ui.label(
                                                    RichText::new("获取中")
                                                        .size(12.0)
                                                        .color(palette.primary),
                                                );
                                                ui.spinner();
                                            }
                                            BatchModelRowState::Ok => {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "{} 个模型",
                                                        r.models.len()
                                                    ))
                                                    .size(12.0)
                                                    .color(palette.success),
                                                );
                                                let (ir, _) = ui.allocate_exact_size(
                                                    Vec2::splat(13.0),
                                                    Sense::hover(),
                                                );
                                                paint_icon(
                                                    ui.painter(),
                                                    ir,
                                                    Icon::Check,
                                                    palette.success,
                                                );
                                            }
                                            BatchModelRowState::Fail => {
                                                ui.label(
                                                    RichText::new(&r.error)
                                                        .size(12.0)
                                                        .color(palette.danger),
                                                )
                                                .on_hover_text(&r.error);
                                            }
                                        },
                                    );
                                });
                                if !r.models.is_empty() {
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(r.models.join("、"))
                                            .monospace()
                                            .size(11.5)
                                            .color(palette.text_muted),
                                    );
                                }
                            });
                        ui.add_space(6.0);
                    }
                });

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let no_dl = downloadable.is_empty() || running;
                if ui
                    .add_enabled_ui(!no_dl, |ui| {
                        glyph_button(
                            ui,
                            palette,
                            &format!("导出（{}）", downloadable.len()),
                            BtnKind::Default,
                            BtnSize::Middle,
                            Some(KeyGlyph::Upload),
                            None,
                        )
                    })
                    .inner
                    .clicked()
                {
                    let alive: HashSet<String> = get_key_data_arc()
                        .keys
                        .iter()
                        .map(|k| k.id.clone())
                        .collect();
                    let ids: Vec<String> = downloadable
                        .iter()
                        .map(|r| r.entry.id.clone())
                        .filter(|id| alive.contains(id))
                        .collect();
                    if ids.is_empty() {
                        toast("warn", "这些 API Key 已不在列表里");
                    } else {
                        self.export_modal.open_with(ids);
                    }
                }
                if ui
                    .add_enabled_ui(!no_dl, |ui| {
                        ant_button(
                            ui,
                            palette,
                            "导出 TXT",
                            BtnKind::Default,
                            BtnSize::Middle,
                            Some(Icon::FileText),
                        )
                    })
                    .inner
                    .clicked()
                {
                    self.download_kind = Some(ModelDownloadKind::Txt);
                }
                if ui
                    .add_enabled_ui(!no_dl, |ui| {
                        ant_button(
                            ui,
                            palette,
                            "导出 Excel",
                            BtnKind::Default,
                            BtnSize::Middle,
                            Some(Icon::Download),
                        )
                    })
                    .inner
                    .clicked()
                {
                    self.download_kind = Some(ModelDownloadKind::Xlsx);
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if running {
                        if solid_danger_button(
                            ui,
                            palette,
                            &tr("keysUi.abort", "中止"),
                            BtnSize::Middle,
                            Some(KeyGlyph::Stop),
                        )
                        .clicked()
                        {
                            self.abort();
                        }
                    } else {
                        let all_done = self.started && pending_cnt == 0 && fail_cnt == 0;
                        let retry_fail = self.started && fail_cnt > 0;
                        let action_lbl = if retry_fail {
                            "重试失败项"
                        } else if all_done {
                            "重新获取"
                        } else {
                            "开始获取"
                        };
                        if ui
                            .add_enabled_ui(total > 0, |ui| {
                                ant_button(
                                    ui,
                                    palette,
                                    action_lbl,
                                    BtnKind::Primary,
                                    BtnSize::Middle,
                                    Some(Icon::Refresh),
                                )
                            })
                            .inner
                            .clicked()
                        {
                            self.start(retry_fail, all_done);
                        }
                    }
                    if ant_button(
                        ui,
                        palette,
                        &tr("common.close", "关闭"),
                        BtnKind::Default,
                        BtnSize::Middle,
                        None,
                    )
                    .clicked()
                    {
                        if running {
                            self.abort();
                        }
                        self.open = false;
                    }
                    let _ = batch_concurrency_stepper(ui, palette, running);
                });
            });
        });

        if !open {
            if running {
                self.abort();
            }
            self.open = false;
        }

        self.export_modal
            .show(ctx, shared, "key_batch_models_export_modal");

        if let Some(kind) = self.download_kind {
            let mut dl_open = true;
            let title = match kind {
                ModelDownloadKind::Txt => "选择导出字段（TXT）",
                ModelDownloadKind::Xlsx => "选择导出字段（Excel）",
            };
            modal_window(ctx, "key_batch_models_fields_modal", title, 420.0, &mut dl_open, |ui| {
                ui.label(
                    RichText::new("选择要导出的字段，按 API Key → 邮箱 → 模型数量 → 模型列表 的顺序排列。")
                        .size(12.0)
                        .color(palette.text_muted),
                );
                ui.add_space(8.0);
                ui.checkbox(&mut self.field_key, "API Key");
                ui.checkbox(&mut self.field_email, "邮箱");
                ui.checkbox(&mut self.field_count, "模型数量");
                ui.checkbox(&mut self.field_models, "模型列表");
                ui.add_space(12.0);
                let any_field =
                    self.field_key || self.field_email || self.field_count || self.field_models;
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled_ui(
                                any_field && !self.download_busy && !downloadable.is_empty(),
                                |ui| {
                                    ant_button(
                                        ui,
                                        palette,
                                        "下载",
                                        BtnKind::Primary,
                                        BtnSize::Middle,
                                        Some(Icon::Download),
                                    )
                                },
                            )
                            .inner
                            .clicked()
                        {
                            let list: Vec<BatchModelRow> =
                                downloadable.iter().map(|r| (*r).clone()).collect();
                            let count = list.len();
                            let fk = self.field_key;
                            let fe = self.field_email;
                            let fc = self.field_count;
                            let fm = self.field_models;
                            let ext = if kind == ModelDownloadKind::Txt {
                                "txt"
                            } else {
                                "xlsx"
                            };
                            let filename = format!("key-models-{count}个-{}.{ext}", export_stamp());
                            let out = self.download_done.clone();
                            self.download_busy = true;
                            spawn(async move {
                                let res = match kind {
                                    ModelDownloadKind::Txt => {
                                        let mut lines = Vec::with_capacity(list.len());
                                        for r in &list {
                                            let mut segs = Vec::new();
                                            if fk {
                                                segs.push(r.entry.key.clone());
                                            }
                                            if fe {
                                                segs.push(r.entry.email.clone().unwrap_or_default());
                                            }
                                            if fc {
                                                segs.push(r.models.len().to_string());
                                            }
                                            if fm {
                                                segs.push(r.models.join(","));
                                            }
                                            lines.push(segs.join("----"));
                                        }
                                        let content = format!("{}\n", lines.join("\n"));
                                        export_to_file(&content, &filename).await
                                    }
                                    ModelDownloadKind::Xlsx => {
                                        let mut columns = Vec::new();
                                        if fk {
                                            columns.push(XlsxColumn {
                                                title: "API Key".to_string(),
                                                width: Some(48.0),
                                                format: None,
                                                decimals: None,
                                            });
                                        }
                                        if fe {
                                            columns.push(XlsxColumn {
                                                title: "邮箱".to_string(),
                                                width: Some(30.0),
                                                format: None,
                                                decimals: None,
                                            });
                                        }
                                        if fc {
                                            columns.push(XlsxColumn {
                                                title: "模型数量".to_string(),
                                                width: Some(10.0),
                                                format: Some("number".to_string()),
                                                decimals: Some(0),
                                            });
                                        }
                                        if fm {
                                            columns.push(XlsxColumn {
                                                title: "模型列表".to_string(),
                                                width: Some(120.0),
                                                format: None,
                                                decimals: None,
                                            });
                                        }
                                        let rows_val: Vec<Vec<Value>> = list
                                            .iter()
                                            .map(|r| {
                                                let mut row = Vec::new();
                                                if fk {
                                                    row.push(Value::String(r.entry.key.clone()));
                                                }
                                                if fe {
                                                    row.push(
                                                        r.entry
                                                            .email
                                                            .clone()
                                                            .map(Value::String)
                                                            .unwrap_or(Value::Null),
                                                    );
                                                }
                                                if fc {
                                                    row.push(Value::Number(
                                                        (r.models.len() as u64).into(),
                                                    ));
                                                }
                                                if fm {
                                                    row.push(Value::String(r.models.join(", ")));
                                                }
                                                row
                                            })
                                            .collect();
                                        let sheet = XlsxSheet {
                                            name: "模型列表".to_string(),
                                            columns,
                                            rows: rows_val,
                                        };
                                        export_to_xlsx(&sheet, &filename).await
                                    }
                                }
                                .map(|v| {
                                    (
                                        v.get("saved").and_then(|b| b.as_bool()).unwrap_or(false),
                                        count,
                                    )
                                });
                                *out.lock().unwrap() = Some(res);
                                repaint();
                            });
                        }
                        if ui
                            .add_enabled_ui(!self.download_busy, |ui| {
                                ant_button(
                                    ui,
                                    palette,
                                    "取消",
                                    BtnKind::Default,
                                    BtnSize::Middle,
                                    None,
                                )
                            })
                            .inner
                            .clicked()
                        {
                            self.download_kind = None;
                        }
                        if self.download_busy {
                            ui.spinner();
                        }
                    });
                });
            });
            if !dl_open && !self.download_busy {
                self.download_kind = None;
            }
        }
    }
}

// ============ 7. 批量设置备注 ============

#[derive(Default)]
struct BatchNoteState {
    open: bool,
    ids: Vec<String>,
    note: String,
}

impl BatchNoteState {
    fn open(&mut self, ids: Vec<String>) {
        self.ids = ids;
        self.note = if self.ids.len() == 1 {
            find_key(&self.ids[0])
                .and_then(|k| k.note)
                .unwrap_or_default()
        } else {
            String::new()
        };
        self.open = true;
    }

    fn show(&mut self, ctx: &egui::Context, shared: &UiShared<'_>) {
        if !self.open {
            return;
        }
        let palette = shared.palette;
        let single = self.ids.len() == 1;
        let title = if single {
            "设置备注"
        } else {
            "批量设置备注"
        };
        let mut open = self.open;
        modal_window(ctx, "key_batch_note_modal", title, 500.0, &mut open, |ui| {
            let tip = if single {
                "留空则清空该 Key 的备注。".to_string()
            } else {
                format!(
                    "将覆盖所选 {} 个 Key 的备注；留空则清空这些 Key 的备注。",
                    self.ids.len()
                )
            };
            ui.label(RichText::new(tip).size(12.0).color(palette.text_muted));
            ui.add_space(8.0);
            egui::ScrollArea::vertical()
                .id_salt("key_batch_note_scroll")
                .max_height(120.0)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut self.note)
                            .desired_width(f32::INFINITY)
                            .desired_rows(3)
                            .hint_text("例如：本地网关 / 待观察 / 某渠道"),
                    );
                });
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ant_button(ui, palette, "保存", BtnKind::Primary, BtnSize::Middle, None)
                        .clicked()
                    {
                        if self.ids.is_empty() {
                            toast("info", "没有选中的 Key");
                        } else {
                            let target: HashSet<&str> =
                                self.ids.iter().map(String::as_str).collect();
                            let next_val = if self.note.trim().is_empty() {
                                None
                            } else {
                                Some(self.note.trim().to_string())
                            };
                            let data = get_key_data_arc();
                            let changed = data
                                .keys
                                .iter()
                                .filter(|k| target.contains(k.id.as_str()) && k.note != next_val)
                                .count();
                            set_keys_note(&self.ids, &self.note);
                            toast(
                                "success",
                                if next_val.is_some() {
                                    format!("已为 {changed} 个 Key 设置备注")
                                } else {
                                    format!("已清空 {changed} 个 Key 的备注")
                                },
                            );
                            self.open = false;
                        }
                    }
                    if ant_button(ui, palette, "取消", BtnKind::Default, BtnSize::Middle, None)
                        .clicked()
                    {
                        self.open = false;
                    }
                });
            });
        });
        self.open = open && self.open;
    }
}

// ============ 8. 分组统计辅助 & 分组管理弹窗 & 批量设置分组弹窗 ============

pub fn sorted_key_groups(data: &KeyGatewayData) -> Vec<AccountGroup> {
    let mut groups = data.groups.clone().unwrap_or_default();
    groups.sort_by_key(|g| g.order);
    groups
}

pub const UNGROUPED_ID: &str = "__none__";

pub fn count_keys_by_group(
    data: &KeyGatewayData,
    groups: &[AccountGroup],
) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    counts.insert(UNGROUPED_ID.to_string(), 0);
    for g in groups {
        counts.insert(g.id.clone(), 0);
    }
    for entry in &data.keys {
        if is_key_trashed(entry) {
            continue;
        }
        let mut matched = false;
        for gid in group_ids_of_key(entry) {
            if let Some(c) = counts.get_mut(&gid) {
                *c += 1;
                matched = true;
            }
        }
        if !matched {
            *counts.get_mut(UNGROUPED_ID).unwrap() += 1;
        }
    }
    counts
}

#[derive(Default)]
struct GroupManageState {
    open: bool,
    new_name: String,
    checked: HashSet<String>,
    renaming_id: Option<String>,
    rename_value: String,
    rename_error: String,
    confirm_delete_ids: Option<Vec<String>>,
}

impl GroupManageState {
    fn open(&mut self) {
        self.open = true;
        self.new_name.clear();
        self.checked.clear();
        self.renaming_id = None;
        self.rename_value.clear();
        self.rename_error.clear();
        self.confirm_delete_ids = None;
    }

    fn add_group(&mut self, groups: &[AccountGroup]) {
        let name = self.new_name.trim().to_string();
        if name.is_empty() {
            return;
        }
        if let Some(existing) = groups.iter().find(|g| g.name == name) {
            self.new_name.clear();
            toast("warn", format!("分组「{}」已存在", existing.name));
            return;
        }
        let mut next = groups.to_vec();
        next.push(AccountGroup {
            id: Uuid::new_v4().to_string(),
            name: name.clone(),
            order: next.len() as i64,
        });
        set_key_groups(next);
        self.new_name.clear();
        toast("success", format!("已添加分组「{name}」"));
    }

    fn show(&mut self, ctx: &egui::Context, shared: &UiShared<'_>) {
        if !self.open {
            return;
        }
        let palette = shared.palette;
        let data = get_key_data_arc();
        let groups = sorted_key_groups(&data);
        let counts = count_keys_by_group(&data, &groups);
        let alive: HashSet<&str> = groups.iter().map(|g| g.id.as_str()).collect();
        self.checked.retain(|id| alive.contains(id.as_str()));

        let all_checked = !groups.is_empty() && self.checked.len() == groups.len();
        let checked_items: usize = self
            .checked
            .iter()
            .map(|id| counts.get(id).copied().unwrap_or(0))
            .sum();

        let mut open = self.open;
        modal_window(ctx, "key_group_manage_modal", "管理分组", 720.0, &mut open, |ui| {
            ui.horizontal(|ui| {
                let input_w = (ui.available_width() - 96.0).max(160.0);
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.new_name)
                        .desired_width(input_w)
                        .char_limit(30)
                        .hint_text("新建分组名称"),
                );
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let add_btn = ui.add_enabled_ui(!self.new_name.trim().is_empty(), |ui| {
                    ant_button(
                        ui,
                        palette,
                        "添加",
                        BtnKind::Primary,
                        BtnSize::Middle,
                        Some(Icon::Plus),
                    )
                });
                if add_btn.inner.clicked() || enter {
                    self.add_group(&groups);
                }
            });

            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                let hint = if self.checked.is_empty() {
                    "点击分组勾选，支持上下调整排序、改名或删除".to_string()
                } else {
                    format!("已选 {} 个分组，共 {checked_items} 个 Key", self.checked.len())
                };
                ui.label(RichText::new(hint).size(12.0).color(palette.text_muted));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled_ui(!self.checked.is_empty(), |ui| {
                            ant_button(
                                ui,
                                palette,
                                "批量删除",
                                BtnKind::Danger,
                                BtnSize::Small,
                                Some(Icon::Trash),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        self.confirm_delete_ids = Some(self.checked.iter().cloned().collect());
                    }
                    if ui
                        .add_enabled_ui(!groups.is_empty(), |ui| {
                            ant_button(ui, palette, "反选", BtnKind::Default, BtnSize::Small, None)
                        })
                        .inner
                        .clicked()
                    {
                        let next: HashSet<String> = groups
                            .iter()
                            .filter(|g| !self.checked.contains(&g.id))
                            .map(|g| g.id.clone())
                            .collect();
                        self.checked = next;
                    }
                    if ui
                        .add_enabled_ui(!groups.is_empty(), |ui| {
                            ant_button(
                                ui,
                                palette,
                                if all_checked { "取消全选" } else { "全选" },
                                BtnKind::Default,
                                BtnSize::Small,
                                None,
                            )
                        })
                        .inner
                        .clicked()
                    {
                        if all_checked {
                            self.checked.clear();
                        } else {
                            self.checked = groups.iter().map(|g| g.id.clone()).collect();
                        }
                    }
                });
            });

            ui.add_space(8.0);
            if groups.is_empty() {
                Frame::new()
                    .fill(palette.bg_block)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(24))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new("还没有分组，先在上面新建一个")
                                    .color(palette.text_muted),
                            );
                        });
                    });
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("key_group_manage_scroll")
                    .max_height(340.0)
                    .show(ui, |ui| {
                        let mut move_op: Option<(usize, isize)> = None;
                        for (idx, g) in groups.iter().enumerate() {
                            let is_chk = self.checked.contains(&g.id);
                            let cnt = counts.get(&g.id).copied().unwrap_or(0);
                            let stroke = if is_chk {
                                Stroke::new(1.5, palette.primary)
                            } else {
                                Stroke::new(1.0, palette.border)
                            };
                            Frame::new()
                                .fill(palette.bg_block)
                                .stroke(stroke)
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let mut checked = is_chk;
                                        if ui.checkbox(&mut checked, "").changed() {
                                            if checked {
                                                self.checked.insert(g.id.clone());
                                            } else {
                                                self.checked.remove(&g.id);
                                            }
                                        }
                                        ui.label(strong(&g.name, 13.5).color(palette.text_primary));
                                        ui.label(
                                            RichText::new(format!("({cnt})"))
                                                .size(12.0)
                                                .color(palette.text_muted),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ant_button(
                                                    ui,
                                                    palette,
                                                    "删除",
                                                    BtnKind::Danger,
                                                    BtnSize::Small,
                                                    None,
                                                )
                                                .clicked()
                                                {
                                                    self.confirm_delete_ids =
                                                        Some(vec![g.id.clone()]);
                                                }
                                                if ant_button(
                                                    ui,
                                                    palette,
                                                    "改名",
                                                    BtnKind::Default,
                                                    BtnSize::Small,
                                                    None,
                                                )
                                                .clicked()
                                                {
                                                    self.renaming_id = Some(g.id.clone());
                                                    self.rename_value = g.name.clone();
                                                    self.rename_error.clear();
                                                }
                                                if ui
                                                    .add_enabled_ui(idx + 1 < groups.len(), |ui| {
                                                        ant_button(
                                                            ui,
                                                            palette,
                                                            "下移",
                                                            BtnKind::Default,
                                                            BtnSize::Small,
                                                            None,
                                                        )
                                                    })
                                                    .inner
                                                    .clicked()
                                                {
                                                    move_op = Some((idx, 1));
                                                }
                                                if ui
                                                    .add_enabled_ui(idx > 0, |ui| {
                                                        ant_button(
                                                            ui,
                                                            palette,
                                                            "上移",
                                                            BtnKind::Default,
                                                            BtnSize::Small,
                                                            None,
                                                        )
                                                    })
                                                    .inner
                                                    .clicked()
                                                {
                                                    move_op = Some((idx, -1));
                                                }
                                            },
                                        );
                                    });
                                });
                            ui.add_space(6.0);
                        }
                        if let Some((idx, delta)) = move_op {
                            let target = (idx as isize + delta) as usize;
                            if target < groups.len() {
                                let mut reordered = groups.clone();
                                reordered.swap(idx, target);
                                set_key_groups(reordered);
                            }
                        }
                    });
            }

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ant_button(ui, palette, "关闭", BtnKind::Default, BtnSize::Middle, None)
                        .clicked()
                    {
                        self.open = false;
                    }
                });
            });
        });
        self.open = open && self.open;

        if let Some(ref gid) = self.renaming_id.clone() {
            let mut r_open = true;
            modal_window(ctx, "key_group_rename_modal", "编辑分组名称", 400.0, &mut r_open, |ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.rename_value)
                        .desired_width(f32::INFINITY)
                        .char_limit(30)
                        .hint_text("分组名称"),
                );
                if resp.changed() {
                    self.rename_error.clear();
                }
                if !self.rename_error.is_empty() {
                    ui.label(RichText::new(&self.rename_error).size(12.0).color(palette.danger));
                }
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ant_button(ui, palette, "保存", BtnKind::Primary, BtnSize::Middle, None)
                            .clicked()
                            || enter
                        {
                            let label = self.rename_value.trim().to_string();
                            if label.is_empty() {
                                self.rename_error = "分组名称不能为空".to_string();
                            } else if groups.iter().any(|g| g.id != *gid && g.name == label) {
                                self.rename_error = format!("分组「{label}」已存在");
                            } else {
                                let next: Vec<AccountGroup> = groups
                                    .iter()
                                    .map(|g| {
                                        if g.id == *gid {
                                            AccountGroup {
                                                id: g.id.clone(),
                                                name: label.clone(),
                                                order: g.order,
                                            }
                                        } else {
                                            g.clone()
                                        }
                                    })
                                    .collect();
                                set_key_groups(next);
                                self.renaming_id = None;
                                toast("success", "已修改分组名称");
                            }
                        }
                        if ant_button(ui, palette, "取消", BtnKind::Default, BtnSize::Middle, None)
                            .clicked()
                        {
                            self.renaming_id = None;
                        }
                    });
                });
            });
            if !r_open {
                self.renaming_id = None;
            }
        }

        if let Some(del_ids) = self.confirm_delete_ids.clone() {
            let mut c_open = true;
            modal_window(ctx, "key_group_del_confirm", "确认删除分组", 420.0, &mut c_open, |ui| {
                let items: usize = del_ids
                    .iter()
                    .map(|id| counts.get(id).copied().unwrap_or(0))
                    .sum();
                let label = if del_ids.len() == 1 {
                    groups
                        .iter()
                        .find(|g| g.id == del_ids[0])
                        .map(|g| format!("分组「{}」", g.name))
                        .unwrap_or_else(|| "该分组".to_string())
                } else {
                    format!("选中的 {} 个分组", del_ids.len())
                };
                let msg = if items > 0 {
                    format!("确认删除{label}？其下 {items} 个 Key 会变为未分组，Key 本身不会被删除。")
                } else {
                    format!("确认删除{label}？")
                };
                ui.label(msg);
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if solid_danger_button(ui, palette, "确认删除", BtnSize::Middle, None)
                            .clicked()
                        {
                            let del_set: HashSet<&str> =
                                del_ids.iter().map(String::as_str).collect();
                            let next: Vec<AccountGroup> = groups
                                .iter()
                                .filter(|g| !del_set.contains(g.id.as_str()))
                                .cloned()
                                .collect();
                            set_key_groups(next);
                            self.confirm_delete_ids = None;
                            toast("success", format!("已删除 {} 个分组", del_ids.len()));
                        }
                        if ant_button(ui, palette, "取消", BtnKind::Default, BtnSize::Middle, None)
                            .clicked()
                        {
                            self.confirm_delete_ids = None;
                        }
                    });
                });
            });
            if !c_open {
                self.confirm_delete_ids = None;
            }
        }
    }
}

#[derive(Default)]
struct GroupPickerState {
    open: bool,
    ids: Vec<String>,
    picked: HashSet<String>,
    confirm_unassign: bool,
}

impl GroupPickerState {
    fn open(&mut self, ids: Vec<String>) {
        self.ids = ids;
        self.picked.clear();
        if self.ids.len() == 1 {
            if let Some(entry) = find_key(&self.ids[0]) {
                for gid in group_ids_of_key(&entry) {
                    self.picked.insert(gid);
                }
            }
        }
        self.confirm_unassign = false;
        self.open = true;
    }

    fn show(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        if !self.open {
            return;
        }
        let palette = shared.palette;
        let data = get_key_data_arc();
        let groups = sorted_key_groups(&data);
        let counts = count_keys_by_group(&data, &groups);
        let alive: HashSet<&str> = groups.iter().map(|g| g.id.as_str()).collect();
        self.picked.retain(|id| alive.contains(id.as_str()));

        let single = self.ids.len() == 1;
        let can_submit = single || !self.picked.is_empty();
        let title = format!("设置分组（{}个API Key）", self.ids.len());
        let mut open = self.open;
        let mut open_manage = false;

        modal_window(ctx, "key_group_picker_modal", &title, 680.0, &mut open, |ui| {
            ui.label(
                RichText::new(format!(
                    "可多选。保存后，所选 {} 个 Key 的分组会替换为选中的这些分组。",
                    self.ids.len()
                ))
                .size(12.0)
                .color(palette.text_muted),
            );
            ui.add_space(8.0);

            if groups.is_empty() {
                Frame::new()
                    .fill(palette.bg_block)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(24))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new("还没有分组，点左下角「管理分组」新建")
                                    .color(palette.text_muted),
                            );
                        });
                    });
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("key_group_picker_scroll")
                    .max_height(340.0)
                    .show(ui, |ui| {
                        for chunk in groups.chunks(3) {
                            ui.columns(3, |cols| {
                                for (col_idx, g) in chunk.iter().enumerate() {
                                    let sel = self.picked.contains(&g.id);
                                    let cnt = counts.get(&g.id).copied().unwrap_or(0);
                                    let stroke = if sel {
                                        Stroke::new(1.5, palette.primary)
                                    } else {
                                        Stroke::new(1.0, palette.border)
                                    };
                                    let fill = if sel {
                                        palette.primary_soft
                                    } else {
                                        palette.bg_block
                                    };
                                    let resp = Frame::new()
                                        .fill(fill)
                                        .stroke(stroke)
                                        .corner_radius(CornerRadius::same(10))
                                        .inner_margin(Margin::symmetric(12, 9))
                                        .show(&mut cols[col_idx], |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                ui.label(strong(&g.name, 13.5).color(palette.text_primary));
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        ui.label(
                                                            RichText::new(format!("{cnt}"))
                                                                .size(12.0)
                                                                .color(palette.text_muted),
                                                        );
                                                    },
                                                );
                                            });
                                        })
                                        .response
                                        .interact(egui::Sense::click());
                                    if resp.clicked() {
                                        if sel {
                                            self.picked.remove(&g.id);
                                        } else {
                                            self.picked.insert(g.id.clone());
                                        }
                                    }
                                }
                            });
                            ui.add_space(6.0);
                        }
                    });
            }

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ant_button(ui, palette, "管理分组", BtnKind::Default, BtnSize::Middle, None)
                    .clicked()
                {
                    open_manage = true;
                }
                if ui
                    .add_enabled_ui(!self.ids.is_empty(), |ui| {
                        ant_button(
                            ui,
                            palette,
                            &format!("移出分组（{}）", self.ids.len()),
                            BtnKind::Danger,
                            BtnSize::Middle,
                            None,
                        )
                    })
                    .inner
                    .clicked()
                {
                    self.confirm_unassign = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let save_lbl = if self.picked.is_empty() {
                        "保存".to_string()
                    } else {
                        format!("保存（{}）", self.picked.len())
                    };
                    if ui
                        .add_enabled_ui(can_submit, |ui| {
                            ant_button(
                                ui,
                                palette,
                                &save_lbl,
                                BtnKind::Primary,
                                BtnSize::Middle,
                                None,
                            )
                        })
                        .inner
                        .clicked()
                    {
                        let wanted: Vec<String> = groups
                            .iter()
                            .filter(|g| self.picked.contains(&g.id))
                            .map(|g| g.id.clone())
                            .collect();
                        match set_keys_group(&self.ids, &wanted) {
                            Ok(_) => {
                                if wanted.is_empty() {
                                    toast(
                                        "success",
                                        format!("已将 {} 个 Key 移出分组", self.ids.len()),
                                    );
                                } else {
                                    let names: Vec<String> = groups
                                        .iter()
                                        .filter(|g| self.picked.contains(&g.id))
                                        .map(|g| format!("「{}」", g.name))
                                        .collect();
                                    toast(
                                        "success",
                                        format!(
                                            "已将 {} 个 Key 设置为 {}",
                                            self.ids.len(),
                                            names.join("、")
                                        ),
                                    );
                                }
                                self.open = false;
                            }
                            Err(e) => toast("error", e),
                        }
                    }
                    if ant_button(ui, palette, "取消", BtnKind::Default, BtnSize::Middle, None)
                        .clicked()
                    {
                        self.open = false;
                    }
                });
            });
        });

        self.open = open && self.open;
        if open_manage {
            shared.push(crate::ui::views::context::UiAction::OpenKeyModal(
                KeyModalRequest::GroupManage,
            ));
        }

        if self.confirm_unassign {
            let mut u_open = true;
            modal_window(ctx, "key_group_unassign_confirm", "移出分组", 420.0, &mut u_open, |ui| {
                ui.label(format!(
                    "确认将所选 {} 个 Key 移出分组？Key 本身与分组都不会被删除。",
                    self.ids.len()
                ));
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if solid_danger_button(ui, palette, "移出分组", BtnSize::Middle, None)
                            .clicked()
                        {
                            match set_keys_group(&self.ids, &[]) {
                                Ok(_) => {
                                    toast(
                                        "success",
                                        format!("已将 {} 个 Key 移出分组", self.ids.len()),
                                    );
                                    self.confirm_unassign = false;
                                    self.open = false;
                                }
                                Err(e) => toast("error", e),
                            }
                        }
                        if ant_button(ui, palette, "取消", BtnKind::Default, BtnSize::Middle, None)
                            .clicked()
                        {
                            self.confirm_unassign = false;
                        }
                    });
                });
            });
            if !u_open {
                self.confirm_unassign = false;
            }
        }
    }
}

// ============ 9. API Key 积分变化历史弹窗 ============

#[derive(Default)]
struct KeyUsageHistoryState {
    open: bool,
    key_id: String,
    entries: Vec<UsageHistoryEntry>,
    confirm_clear: bool,
    export_busy: bool,
    export_done: Arc<Mutex<Option<Result<(bool, usize), String>>>>,
}

impl KeyUsageHistoryState {
    fn open(&mut self, raw_id: String) {
        let key_id = raw_id.strip_prefix("key:").unwrap_or(&raw_id).to_string();
        self.key_id = key_id;
        self.confirm_clear = false;
        self.export_busy = false;
        *self.export_done.lock().unwrap() = None;
        self.reload();
        self.open = true;
    }

    fn reload(&mut self) {
        let subject = format!("key:{}", self.key_id);
        self.entries = get_usage_history(&subject);
    }

    fn breakdown_text(entry: &UsageHistoryEntry, precision: bool) -> String {
        let mut parts = Vec::new();
        if let Some(lim) = entry.base_limit.filter(|&l| l > 0.0) {
            parts.push(format!(
                "基础 {}",
                format_credits_pair(entry.base_current, Some(lim), precision, true)
            ));
        }
        if let Some(lim) = entry.free_trial_limit.filter(|&l| l > 0.0) {
            parts.push(format!(
                "试用 {}",
                format_credits_pair(entry.free_trial_current, Some(lim), precision, true)
            ));
        }
        if let Some(lim) = entry.bonus_limit.filter(|&l| l > 0.0) {
            parts.push(format!(
                "奖励 {}",
                format_credits_pair(entry.bonus_current, Some(lim), precision, true)
            ));
        }
        if parts.is_empty() {
            "—".to_string()
        } else {
            parts.join(" · ")
        }
    }

    fn show(&mut self, ctx: &egui::Context, shared: &UiShared<'_>) {
        if !self.open {
            return;
        }
        if let Some(res) = self.export_done.lock().unwrap().take() {
            self.export_busy = false;
            match res {
                Ok((true, count)) => toast("success", format!("已导出 {count} 条记录")),
                Ok((false, _)) => {}
                Err(e) => toast("error", e),
            }
        }

        let palette = shared.palette;
        let settings = get_settings();
        let precision = settings.usage_precision;
        let mask_key =
            settings.privacy_mode && settings.key_privacy_fields.iter().any(|f| f == "apiKey");
        let entry_opt = find_key(&self.key_id);
        let label = entry_opt
            .as_ref()
            .map(|e| display_key(&e.key, mask_key))
            .unwrap_or_else(|| self.key_id.clone());
        let pct = entry_opt
            .as_ref()
            .and_then(|e| match (e.used_credits, e.total_credits) {
                (Some(u), Some(t)) if t > 0.0 => Some((u / t).clamp(0.0, 1.0)),
                _ => None,
            })
            .unwrap_or(0.0);
        let accent = usage_color(pct);

        let mut open = self.open;
        modal_window(ctx, "key_usage_history_modal", "积分变化", 840.0, &mut open, |ui| {
            ui.horizontal_wrapped(|ui| {
                let _ = ant_tag(ui, palette, &label, TagColor::Purple);
                if let (Some(first), Some(last)) = (self.entries.first(), self.entries.last()) {
                    let consumed: f64 = self
                        .entries
                        .iter()
                        .map(|e| if e.delta > 0.0 { e.delta } else { 0.0 })
                        .sum();
                    ui.label(format!("共 {} 条记录", self.entries.len()));
                    ui.label(
                        RichText::new(format!("{} 起", format_full_datetime(Some(first.at))))
                            .color(palette.text_muted),
                    );
                    ui.label(
                        strong(
                            format!(
                                "期间累计消耗 {}",
                                format_credits(Some(consumed), precision)
                            ),
                            13.0,
                        )
                        .color(accent),
                    );
                    ui.label(
                        RichText::new(format!(
                            "最新 {}",
                            format_credits_pair(
                                Some(last.current),
                                Some(last.limit),
                                precision,
                                false
                            )
                        ))
                        .color(palette.text_muted),
                    );
                } else {
                    ui.label(
                        RichText::new("还没有记录，刷新一次用量后就会开始累积")
                            .color(palette.text_muted),
                    );
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled_ui(!self.entries.is_empty(), |ui| {
                            ant_button(
                                ui,
                                palette,
                                "清空",
                                BtnKind::Danger,
                                BtnSize::Small,
                                Some(Icon::Trash),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        self.confirm_clear = true;
                    }
                    if ant_button(
                        ui,
                        palette,
                        "刷新",
                        BtnKind::Default,
                        BtnSize::Small,
                        Some(Icon::Refresh),
                    )
                    .clicked()
                    {
                        self.reload();
                    }
                    if ui
                        .add_enabled_ui(!self.entries.is_empty() && !self.export_busy, |ui| {
                            ant_button(
                                ui,
                                palette,
                                "导出 Excel",
                                BtnKind::Default,
                                BtnSize::Small,
                                Some(Icon::Download),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        let rows_desc: Vec<UsageHistoryEntry> =
                            self.entries.iter().rev().cloned().collect();
                        let count = rows_desc.len();
                        let decimals = if precision { 2 } else { 0 };
                        let sheet = XlsxSheet {
                            name: "积分变化".to_string(),
                            columns: vec![
                                XlsxColumn {
                                    title: "时间".to_string(),
                                    width: Some(21.0),
                                    format: Some("datetime".to_string()),
                                    decimals: None,
                                },
                                XlsxColumn {
                                    title: "已用积分".to_string(),
                                    width: Some(13.0),
                                    format: Some("number".to_string()),
                                    decimals: Some(decimals),
                                },
                                XlsxColumn {
                                    title: "总额度".to_string(),
                                    width: Some(13.0),
                                    format: Some("number".to_string()),
                                    decimals: Some(decimals),
                                },
                                XlsxColumn {
                                    title: "变化".to_string(),
                                    width: Some(11.0),
                                    format: Some("number".to_string()),
                                    decimals: Some(decimals),
                                },
                                XlsxColumn {
                                    title: "占比".to_string(),
                                    width: Some(10.0),
                                    format: Some("percent".to_string()),
                                    decimals: Some(2),
                                },
                                XlsxColumn {
                                    title: "额度构成".to_string(),
                                    width: Some(46.0),
                                    format: None,
                                    decimals: None,
                                },
                            ],
                            rows: rows_desc
                                .iter()
                                .map(|e| {
                                    vec![
                                        Value::Number(e.at.into()),
                                        serde_json::json!(e.current),
                                        serde_json::json!(e.limit),
                                        serde_json::json!(e.delta),
                                        serde_json::json!(e.percent_used),
                                        Value::String(Self::breakdown_text(e, precision)),
                                    ]
                                })
                                .collect(),
                        };
                        let safe = safe_name_part(&label);
                        let prefix = if safe.is_empty() {
                            String::new()
                        } else {
                            format!("{safe}-")
                        };
                        let filename = format!("kiro-usage-{prefix}{}.xlsx", export_stamp());
                        let out = self.export_done.clone();
                        self.export_busy = true;
                        spawn(async move {
                            let res = export_to_xlsx(&sheet, &filename).await.map(|v| {
                                (
                                    v.get("saved").and_then(|b| b.as_bool()).unwrap_or(false),
                                    count,
                                )
                            });
                            *out.lock().unwrap() = Some(res);
                            repaint();
                        });
                    }
                });
            });

            ui.add_space(8.0);
            let points: Vec<LinePoint> = self
                .entries
                .iter()
                .map(|e| {
                    let dt = format_full_datetime(Some(e.at));
                    let delta_str = if e.delta.abs() < 1e-6 {
                        "—".to_string()
                    } else if e.delta > 0.0 {
                        format!("+{}", format_credits(Some(e.delta), precision))
                    } else {
                        format_credits(Some(e.delta), precision)
                    };
                    LinePoint {
                        label: dt.clone(),
                        value: e.current,
                        detail: format!(
                            "{dt}\n已用 {} / {}\n变化 {delta_str}",
                            format_credits(Some(e.current), precision),
                            format_credits(Some(e.limit), precision)
                        ),
                    }
                })
                .collect();
            line_chart(ui, palette, &points, accent, 200.0);

            ui.add_space(10.0);
            egui::ScrollArea::vertical()
                .id_salt("key_usage_table_scroll")
                .max_height(240.0)
                .show(ui, |ui| {
                    egui::Grid::new(egui::Id::NULL.with("key_usage_table"))
                        .num_columns(5)
                        .striped(true)
                        .spacing([14.0, 6.0])
                        .show(ui, |ui| {
                            for h in ["时间", "已用积分", "变化", "占比", "额度构成"] {
                                ui.label(strong(h, 13.0).color(palette.text_primary));
                            }
                            ui.end_row();
                            for e in self.entries.iter().rev() {
                                ui.label(format_full_datetime(Some(e.at)));
                                ui.label(format_credits(Some(e.current), precision));
                                let (d_str, d_col) = if e.delta.abs() < 1e-6 {
                                    ("—".to_string(), palette.text_muted)
                                } else if e.delta > 0.0 {
                                    (
                                        format!("+{}", format_credits(Some(e.delta), precision)),
                                        palette.danger,
                                    )
                                } else {
                                    (
                                        format_credits(Some(e.delta), precision),
                                        palette.success,
                                    )
                                };
                                ui.label(RichText::new(d_str).color(d_col));
                                ui.label(format!("{:.2}%", e.percent_used * 100.0));
                                ui.label(
                                    RichText::new(Self::breakdown_text(e, precision))
                                        .size(12.0)
                                        .color(palette.text_muted),
                                );
                                ui.end_row();
                            }
                        });
                });
        });
        self.open = open && self.open;

        if self.confirm_clear {
            let mut c_open = true;
            modal_window(ctx, "key_usage_clear_confirm", "清空积分日志", 400.0, &mut c_open, |ui| {
                ui.label("清空该 API Key 的全部积分日志？此操作不可撤销。");
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if solid_danger_button(ui, palette, "清空", BtnSize::Middle, None).clicked()
                        {
                            let cleared = clear_usage_history(&format!("key:{}", self.key_id));
                            self.entries.clear();
                            self.confirm_clear = false;
                            toast("success", format!("已清空 {cleared} 条记录"));
                        }
                        if ant_button(ui, palette, "取消", BtnKind::Default, BtnSize::Middle, None)
                            .clicked()
                        {
                            self.confirm_clear = false;
                        }
                    });
                });
            });
            if !c_open {
                self.confirm_clear = false;
            }
        }
    }
}

// ============ 10. 网关调用历史弹窗（供 KeyModalsState 与 KeysViewState 复用） ============

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GatewayHistoryMetric {
    #[default]
    Requests,
    SuccessRate,
    Credits,
}

#[derive(Default)]
pub struct GatewayHistoryModalState {
    pub open: bool,
    pub key_id: String,
    pub allow_key_switch: bool,
    pub metric: GatewayHistoryMetric,
    chart_as_bar: bool,
    points: Vec<GatewayCallPoint>,
    confirm_reset: bool,
}

impl GatewayHistoryModalState {
    pub fn open_for(&mut self, key_id: String, metric: GatewayHistoryMetric, allow_switch: bool) {
        self.key_id = key_id;
        self.metric = metric;
        self.allow_key_switch = allow_switch;
        self.confirm_reset = false;
        self.reload();
        self.open = true;
    }

    pub fn reload(&mut self) {
        if self.key_id.is_empty() {
            self.points.clear();
        } else {
            self.points = get_points(&self.key_id);
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, shared: &UiShared<'_>, id_salt: &str) {
        if !self.open {
            return;
        }
        let palette = shared.palette;
        let data = get_key_data_arc();
        if self.key_id.is_empty() && !data.keys.is_empty() {
            self.key_id = data
                .active_key_id
                .clone()
                .unwrap_or_else(|| data.keys[0].id.clone());
            self.reload();
        }

        let (mask_key, _, mask_note) = key_privacy_flags();
        let entry_opt = data.keys.iter().find(|k| k.id == self.key_id);
        let title_label = entry_opt
            .map(|e| {
                let n = display_note(e.note.as_deref(), mask_note);
                if n.is_empty() {
                    mask_short_key(&e.key, mask_key)
                } else {
                    n
                }
            })
            .unwrap_or_else(|| "API Key".to_string());
        let modal_title = format!("网关调用历史 · {title_label}");

        let mut total_req: u64 = 0;
        let mut total_ok: u64 = 0;
        let mut total_credits = 0.0_f64;
        let mut active_minutes: usize = 0;
        for p in &self.points {
            let req = p.requests.max(p.succeeded);
            let ok = p.succeeded.min(req);
            total_req += req;
            total_ok += ok;
            total_credits += p.credits;
            if p.requests > 0 {
                active_minutes += 1;
            }
        }
        let total_fail = total_req.saturating_sub(total_ok);
        let overall_rate = if total_req > 0 {
            (total_ok as f64 / total_req as f64) * 100.0
        } else {
            0.0
        };
        let avg_rpm = if active_minutes > 0 {
            total_req as f64 / active_minutes as f64
        } else {
            0.0
        };

        let mut open = self.open;
        modal_window(ctx, id_salt, &modal_title, 900.0, &mut open, |ui| {
            if self.allow_key_switch && data.keys.len() > 1 {
                ui.horizontal(|ui| {
                    ui.label(strong("选择 API Key", 13.5).color(palette.text_primary));
                    egui::ComboBox::from_id_salt((id_salt, "key_select"))
                        .selected_text(&title_label)
                        .width(340.0)
                        .show_ui(ui, |ui| {
                            let mut next_id = None;
                            for k in &data.keys {
                                let n = display_note(k.note.as_deref(), mask_note);
                                let lbl = if n.is_empty() {
                                    mask_short_key(&k.key, mask_key)
                                } else {
                                    format!("{n} · {}", mask_short_key(&k.key, mask_key))
                                };
                                if ui.selectable_label(k.id == self.key_id, lbl).clicked() {
                                    next_id = Some(k.id.clone());
                                }
                            }
                            if let Some(id) = next_id {
                                self.key_id = id;
                                self.reload();
                            }
                        });
                });
                ui.add_space(6.0);
            }

            ui.columns(5, |cols| {
                stat_tile(
                    &mut cols[0],
                    palette,
                    "对话请求",
                    &total_req.to_string(),
                    "",
                    palette.primary,
                );
                stat_tile(
                    &mut cols[1],
                    palette,
                    "成功 / 失败",
                    &format!("{total_ok} / {total_fail}"),
                    "",
                    if total_fail > 0 {
                        palette.warning
                    } else {
                        palette.success
                    },
                );
                stat_tile(
                    &mut cols[2],
                    palette,
                    "成功率",
                    &if total_req > 0 {
                        format!("{overall_rate:.2}%")
                    } else {
                        "-".to_string()
                    },
                    "",
                    if overall_rate >= 95.0 {
                        palette.success
                    } else if overall_rate >= 80.0 {
                        palette.warning
                    } else {
                        palette.danger
                    },
                );
                stat_tile(
                    &mut cols[3],
                    palette,
                    "累计积分",
                    &format!("{total_credits:.2}"),
                    "",
                    palette.info,
                );
                stat_tile(
                    &mut cols[4],
                    palette,
                    "活跃分钟均值",
                    &if avg_rpm > 0.0 {
                        format!("{avg_rpm:.1}")
                    } else {
                        "-".to_string()
                    },
                    "次/分",
                    palette.text_primary,
                );
            });

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if chip_toggle(
                    ui,
                    palette,
                    "请求数",
                    self.metric == GatewayHistoryMetric::Requests,
                )
                .clicked()
                {
                    self.metric = GatewayHistoryMetric::Requests;
                }
                if chip_toggle(
                    ui,
                    palette,
                    "成功率",
                    self.metric == GatewayHistoryMetric::SuccessRate,
                )
                .clicked()
                {
                    self.metric = GatewayHistoryMetric::SuccessRate;
                }
                if chip_toggle(
                    ui,
                    palette,
                    "积分消耗",
                    self.metric == GatewayHistoryMetric::Credits,
                )
                .clicked()
                {
                    self.metric = GatewayHistoryMetric::Credits;
                }
                ui.add_space(8.0);
                if chip_toggle(ui, palette, "折线图", !self.chart_as_bar).clicked() {
                    self.chart_as_bar = false;
                }
                if chip_toggle(ui, palette, "柱状图", self.chart_as_bar).clicked() {
                    self.chart_as_bar = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled_ui(!self.points.is_empty(), |ui| {
                            ant_button(
                                ui,
                                palette,
                                "清空",
                                BtnKind::Danger,
                                BtnSize::Small,
                                Some(Icon::Trash),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        self.confirm_reset = true;
                    }
                    if ant_button(
                        ui,
                        palette,
                        "刷新",
                        BtnKind::Default,
                        BtnSize::Small,
                        Some(Icon::Refresh),
                    )
                    .clicked()
                    {
                        self.reload();
                    }
                });
            });

            ui.add_space(8.0);
            let accent = match self.metric {
                GatewayHistoryMetric::Requests => palette.info,
                GatewayHistoryMetric::SuccessRate => palette.success,
                GatewayHistoryMetric::Credits => palette.primary,
            };
            if self.chart_as_bar {
                let tail_start = self.points.len().saturating_sub(14);
                let bars: Vec<(String, f64, Color32)> = self.points[tail_start..]
                    .iter()
                    .map(|p| {
                        let req = p.requests.max(p.succeeded);
                        let ok = p.succeeded.min(req);
                        let rate = if req > 0 {
                            ((ok as f64 / req as f64) * 100.0).min(100.0)
                        } else {
                            100.0
                        };
                        let val = match self.metric {
                            GatewayHistoryMetric::Requests => p.requests as f64,
                            GatewayHistoryMetric::SuccessRate => rate,
                            GatewayHistoryMetric::Credits => p.credits,
                        };
                        let lbl = format_full_datetime(Some(p.at));
                        let short_lbl = lbl
                            .split_whitespace()
                            .nth(1)
                            .and_then(|t| t.get(..5))
                            .unwrap_or(&lbl)
                            .to_string();
                        (short_lbl, val, accent)
                    })
                    .collect();
                bar_chart(ui, palette, &bars, 200.0);
            } else {
                let chart_points: Vec<LinePoint> = self
                    .points
                    .iter()
                    .map(|p| {
                        let req = p.requests.max(p.succeeded);
                        let ok = p.succeeded.min(req);
                        let rate = if req > 0 {
                            ((ok as f64 / req as f64) * 100.0).min(100.0)
                        } else {
                            100.0
                        };
                        let val = match self.metric {
                            GatewayHistoryMetric::Requests => p.requests as f64,
                            GatewayHistoryMetric::SuccessRate => rate,
                            GatewayHistoryMetric::Credits => p.credits,
                        };
                        let dt = format_full_datetime(Some(p.at));
                        LinePoint {
                            label: dt.clone(),
                            value: val,
                            detail: format!(
                                "{dt}\n请求 {} · 成功 {} · 成功率 {:.2}%\n积分 {:.2}",
                                p.requests, p.succeeded, rate, p.credits
                            ),
                        }
                    })
                    .collect();
                line_chart(ui, palette, &chart_points, accent, 200.0);
            }

            ui.add_space(10.0);
            egui::ScrollArea::vertical()
                .id_salt((id_salt, "table"))
                .max_height(210.0)
                .show(ui, |ui| {
                    egui::Grid::new(egui::Id::NULL.with((id_salt, "grid")))
                        .num_columns(6)
                        .striped(true)
                        .spacing([18.0, 6.0])
                        .show(ui, |ui| {
                            for h in ["时间（按分钟）", "请求", "成功", "失败", "成功率", "积分"]
                            {
                                ui.label(strong(h, 13.0).color(palette.text_primary));
                            }
                            ui.end_row();
                            for p in self.points.iter().rev() {
                                let req = p.requests.max(p.succeeded);
                                let ok = p.succeeded.min(req);
                                let fail = req.saturating_sub(ok);
                                ui.label(format_full_datetime(Some(p.at)));
                                ui.label(req.to_string());
                                ui.label(ok.to_string());
                                ui.label(
                                    RichText::new(fail.to_string()).color(if fail > 0 {
                                        palette.danger
                                    } else {
                                        palette.text_primary
                                    }),
                                );
                                if req > 0 {
                                    let r = (ok as f64 / req as f64) * 100.0;
                                    let col = if r >= 95.0 {
                                        palette.success
                                    } else if r >= 80.0 {
                                        palette.warning
                                    } else {
                                        palette.danger
                                    };
                                    ui.label(RichText::new(format!("{r:.2}%")).color(col));
                                } else {
                                    ui.label(RichText::new("-").color(palette.text_muted));
                                }
                                ui.label(format!("{:.2}", p.credits));
                                ui.end_row();
                            }
                        });
                });
        });
        self.open = open && self.open;

        if self.confirm_reset {
            let mut r_open = true;
            modal_window(
                ctx,
                "key_gateway_history_reset_confirm",
                "清空该 Key 的网关统计",
                440.0,
                &mut r_open,
                |ui| {
                    ui.label("会同时清掉累计的请求数、成功率与积分消耗，以及全部历史曲线。此操作不可撤销。");
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if solid_danger_button(ui, palette, "清空", BtnSize::Middle, None)
                                .clicked()
                            {
                                reset_gateway_stats(Some(&self.key_id));
                                self.points.clear();
                                self.confirm_reset = false;
                                toast("success", "已清空该 Key 的网关统计");
                            }
                            if ant_button(
                                ui,
                                palette,
                                "取消",
                                BtnKind::Default,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                self.confirm_reset = false;
                            }
                        });
                    });
                },
            );
            if !r_open {
                self.confirm_reset = false;
            }
        }
    }
}

// ============ 11. 连接 Kiro CLI 弹窗 ============

const KIRO_CLI_DOC_URL: &str =
    "https://kiro.dev/docs/getting-started/authentication/#use-the-api-key";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliShellKind {
    Zsh,
    Bash,
    PowerShell,
    Cmd,
}

impl Default for CliShellKind {
    fn default() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::PowerShell
        }
        #[cfg(target_os = "macos")]
        {
            Self::Zsh
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            Self::Bash
        }
    }
}

impl CliShellKind {
    fn command(self, key: &str) -> String {
        match self {
            Self::Zsh => format!("echo 'export KIRO_API_KEY={key}' >> ~/.zshrc\nsource ~/.zshrc"),
            Self::Bash => format!("echo 'export KIRO_API_KEY={key}' >> ~/.bashrc\nsource ~/.bashrc"),
            Self::PowerShell => format!(
                "[Environment]::SetEnvironmentVariable('KIRO_API_KEY', '{key}', 'User')\n$env:KIRO_API_KEY = '{key}'"
            ),
            Self::Cmd => format!("setx KIRO_API_KEY {key}\nset KIRO_API_KEY={key}"),
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Zsh => "追加到 ~/.zshrc（macOS 默认终端）。撤销：删掉 ~/.zshrc 里这一行",
            Self::Bash => "追加到 ~/.bashrc（多数 Linux 发行版默认终端）。撤销：删掉 ~/.bashrc 里这一行",
            Self::PowerShell => "写入 Windows 用户环境变量，PowerShell 与 cmd 都能读到。撤销：把第一行的 Key 换成 $null 再执行",
            Self::Cmd => "写入 Windows 用户环境变量，cmd 与 PowerShell 都能读到。撤销：在「编辑账户的环境变量」里删掉 KIRO_API_KEY",
        }
    }
}

#[derive(Default)]
pub struct KiroCliConnectModalState {
    pub open: bool,
    pub key_id: String,
    pub allow_key_switch: bool,
    shell: CliShellKind,
    env_status: Option<KiroCliEnvStatus>,
    busy: Option<&'static str>,
    env_rx: Arc<Mutex<Option<(&'static str, Result<KiroCliEnvStatus, String>)>>>,
}

impl KiroCliConnectModalState {
    pub fn open_for(&mut self, key_id: String, allow_switch: bool) {
        self.open = true;
        self.key_id = key_id;
        self.allow_key_switch = allow_switch;
        self.shell = CliShellKind::default();
        self.busy = None;
        *self.env_rx.lock().unwrap() = None;
        self.load_status();
    }

    fn load_status(&mut self) {
        let out = self.env_rx.clone();
        spawn(async move {
            let status = kiro_cli_env_status().await;
            *out.lock().unwrap() = Some(("load", Ok(status)));
            repaint();
        });
    }

    fn write_env(&mut self, api_key: String) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some("write");
        let out = self.env_rx.clone();
        spawn(async move {
            let res = write_kiro_cli_env(&api_key).await;
            *out.lock().unwrap() = Some(("write", res));
            repaint();
        });
    }

    fn remove_env(&mut self) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some("remove");
        let out = self.env_rx.clone();
        spawn(async move {
            let res = remove_kiro_cli_env().await;
            *out.lock().unwrap() = Some(("remove", res));
            repaint();
        });
    }

    pub fn show(&mut self, ctx: &egui::Context, shared: &UiShared<'_>, id_salt: &str) {
        if !self.open {
            return;
        }
        if let Some((op, res)) = self.env_rx.lock().unwrap().take() {
            self.busy = None;
            match res {
                Ok(status) => {
                    self.env_status = Some(status);
                    if op == "write" {
                        toast("success", "已写入，新开一个终端即可直接使用 kiro-cli");
                    } else if op == "remove" {
                        toast("success", "已移除 KIRO_API_KEY");
                    }
                }
                Err(e) => {
                    let prefix = if op == "write" {
                        "写入失败"
                    } else {
                        "移除失败"
                    };
                    toast("error", format!("{prefix}：{e}"));
                }
            }
        }

        let palette = shared.palette;
        let data = get_key_data_arc();
        if self.key_id.is_empty() && !data.keys.is_empty() {
            self.key_id = data
                .active_key_id
                .clone()
                .unwrap_or_else(|| data.keys[0].id.clone());
        }
        let (mask_key, _, _) = key_privacy_flags();
        let entry_opt = data.keys.iter().find(|k| k.id == self.key_id);
        let api_key = entry_opt.map(|e| e.key.clone()).unwrap_or_default();
        let shown_key = display_key(&api_key, mask_key);

        let mut open = self.open;
        modal_window(ctx, id_salt, "用 API Key 连接 Kiro CLI", 640.0, &mut open, |ui| {
            ui.label(
                "Kiro CLI 读取环境变量 KIRO_API_KEY 登录，不用浏览器，适合 CI/CD 与自动化脚本。",
            );
            ui.add_space(8.0);

            if self.allow_key_switch && data.keys.len() > 1 {
                ui.horizontal(|ui| {
                    ui.label(strong("选择 API Key", 13.5).color(palette.text_primary));
                    egui::ComboBox::from_id_salt((id_salt, "cli_key_select"))
                        .selected_text(&shown_key)
                        .width(360.0)
                        .show_ui(ui, |ui| {
                            for k in &data.keys {
                                let lbl = display_key(&k.key, mask_key);
                                if ui.selectable_label(k.id == self.key_id, lbl).clicked() {
                                    self.key_id = k.id.clone();
                                }
                            }
                        });
                });
                ui.add_space(6.0);
            }

            let written_this = self
                .env_status
                .as_ref()
                .and_then(|s| s.value.as_deref())
                .is_some_and(|v| !api_key.is_empty() && v == api_key);
            let written_other = self
                .env_status
                .as_ref()
                .and_then(|s| s.value.as_deref())
                .filter(|v| !v.is_empty() && *v != api_key)
                .map(|v| display_key(v, mask_key));

            section_card(ui, palette, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(strong("一键写入", 13.5).color(palette.text_primary));
                    let desc = if cfg!(target_os = "windows") {
                        "写入 Windows 用户环境变量，PowerShell、cmd 新开的窗口都能用"
                    } else {
                        "写入终端启动文件（zsh / bash / fish），新开的终端窗口都能用"
                    };
                    ui.label(RichText::new(desc).size(12.0).color(palette.text_muted));
                });
                ui.add_space(6.0);

                if written_this {
                    ui.horizontal(|ui| {
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                        paint_icon(ui.painter(), ir, Icon::Check, palette.success);
                        ui.label(RichText::new("已写入这个 Key").color(palette.success));
                    });
                } else if let Some(ref other) = written_other {
                    ui.label(
                        RichText::new(format!("当前写着另一个 Key：{other}"))
                            .color(palette.warning),
                    );
                } else {
                    ui.label(RichText::new("尚未写入").color(palette.text_muted));
                }

                if let Some(ref st) = self.env_status {
                    for loc in &st.locations {
                        ui.label(
                            RichText::new(loc)
                                .monospace()
                                .size(11.5)
                                .color(palette.text_muted),
                        );
                    }
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let write_lbl = if written_other.is_some() {
                        "改为这个 Key"
                    } else {
                        "写入"
                    };
                    if ui
                        .add_enabled_ui(!written_this && self.busy.is_none() && !api_key.is_empty(), |ui| {
                            ant_button(
                                ui,
                                palette,
                                write_lbl,
                                BtnKind::Primary,
                                BtnSize::Middle,
                                Some(Icon::Zap),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        self.write_env(api_key.clone());
                    }
                    if self.env_status.as_ref().is_some_and(|s| s.managed) {
                        if ui
                            .add_enabled_ui(self.busy.is_none(), |ui| {
                                ant_button(
                                    ui,
                                    palette,
                                    "移除",
                                    BtnKind::Danger,
                                    BtnSize::Middle,
                                    Some(Icon::Trash),
                                )
                            })
                            .inner
                            .clicked()
                        {
                            self.remove_env();
                        }
                    }
                    if self.busy.is_some() {
                        ui.spinner();
                    }
                });
                ui.add_space(6.0);
                let hint = if cfg!(target_os = "windows") {
                    "已经开着的终端不会自动生效，要新开一个；从已运行的 VS Code 等编辑器里开的终端，要先重启编辑器。"
                } else {
                    "已经开着的终端不会自动生效，要新开一个；或者在当前终端执行 source ~/.zshrc（bash 为 ~/.bashrc）。"
                };
                ui.label(RichText::new(hint).size(11.5).color(palette.text_muted));
            });

            ui.add_space(10.0);
            section_card(ui, palette, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(strong("手动设置", 13.5).color(palette.text_primary));
                    ui.label(
                        RichText::new("复制到终端执行一次，以后新开的终端也都生效")
                            .size(12.0)
                            .color(palette.text_muted),
                    );
                });
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    for (kind, lbl) in [
                        (CliShellKind::Zsh, "macOS（zsh）"),
                        (CliShellKind::Bash, "Linux（bash）"),
                        (CliShellKind::PowerShell, "PowerShell"),
                        (CliShellKind::Cmd, "cmd"),
                    ] {
                        if chip_toggle(ui, palette, lbl, self.shell == kind).clicked() {
                            self.shell = kind;
                        }
                    }
                });
                ui.add_space(8.0);
                let cmd_shown = self.shell.command(&shown_key);
                Frame::new()
                    .fill(palette.bg_block)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_top(|ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&cmd_shown).monospace().size(12.0),
                                )
                                .selectable(true)
                                .wrap(),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::TOP),
                                |ui| {
                                    if ui
                                        .add_enabled_ui(!api_key.is_empty(), |ui| {
                                            ant_button(
                                                ui,
                                                palette,
                                                "复制",
                                                BtnKind::Default,
                                                BtnSize::Small,
                                                Some(Icon::Copy),
                                            )
                                        })
                                        .inner
                                        .clicked()
                                    {
                                        match copy_to_clipboard(&self.shell.command(&api_key)) {
                                            Ok(()) => toast("success", "命令已复制（含完整 API Key）"),
                                            Err(e) => toast("error", e),
                                        }
                                    }
                                },
                            );
                        });
                    });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(self.shell.hint())
                        .size(11.5)
                        .color(palette.text_muted),
                );
            });

            ui.add_space(8.0);
            for line in [
                "• API Key 只支持非交互模式（kiro-cli chat --no-interactive），交互对话仍需浏览器登录",
                "• 已经用 kiro-cli login 登录过时，CLI 优先用登录会话，不会用这个 Key；可运行 kiro-cli whoami 查看当前生效的方式",
                "• 仅 Kiro Pro、Pro+、Pro Max、Power 订阅可用，消耗的是该订阅的积分",
                "• Key 以明文保存在上述位置，是长期有效的凭证，别提交到代码仓库；泄露后请到 Kiro 网页控制台撤销",
            ] {
                ui.label(RichText::new(line).size(11.5).color(palette.text_muted));
            }

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ant_button(
                    ui,
                    palette,
                    "查看 Kiro 官方文档",
                    BtnKind::Link,
                    BtnSize::Small,
                    Some(Icon::ExternalLink),
                )
                .clicked()
                {
                    let _ = open::that(KIRO_CLI_DOC_URL);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ant_button(ui, palette, "关闭", BtnKind::Default, BtnSize::Middle, None)
                        .clicked()
                    {
                        self.open = false;
                    }
                });
            });
        });
        self.open = open && self.open;
    }
}

// ============ 公共入口 KeyModalsState ============

#[derive(Default)]
pub struct KeyModalsState {
    add: AddKeyState,
    import: ImportKeysState,
    export: ExportApiKeysModalState,
    test: KeyTestState,
    batch_test: BatchTestState,
    batch_models: BatchModelsState,
    batch_note: BatchNoteState,
    group_manage: GroupManageState,
    group_picker: GroupPickerState,
    usage_history: KeyUsageHistoryState,
    gateway_history: GatewayHistoryModalState,
    kiro_cli: KiroCliConnectModalState,
}

impl KeyModalsState {
    pub fn open(&mut self, req: KeyModalRequest) {
        let _ = load_keys();
        match req {
            KeyModalRequest::Add => self.add.open(),
            KeyModalRequest::Import => self.import.open(),
            KeyModalRequest::Export(ids) => self.export.open_with(ids),
            KeyModalRequest::Test(id) => self.test.open(id),
            KeyModalRequest::BatchTest(ids) => self.batch_test.open(ids),
            KeyModalRequest::BatchModels(ids) => self.batch_models.open(ids),
            KeyModalRequest::BatchNote(ids) => self.batch_note.open(ids),
            KeyModalRequest::GroupManage => self.group_manage.open(),
            KeyModalRequest::GroupPicker(ids) => self.group_picker.open(ids),
            KeyModalRequest::UsageHistory(id) => self.usage_history.open(id),
            KeyModalRequest::GatewayHistory => {
                let data = get_key_data_arc();
                let id = data
                    .active_key_id
                    .clone()
                    .or_else(|| data.keys.first().map(|k| k.id.clone()))
                    .unwrap_or_default();
                self.gateway_history
                    .open_for(id, GatewayHistoryMetric::Requests, true);
            }
            KeyModalRequest::KiroCliConnect => {
                let data = get_key_data_arc();
                let id = data
                    .active_key_id
                    .clone()
                    .or_else(|| data.keys.first().map(|k| k.id.clone()))
                    .unwrap_or_default();
                self.kiro_cli.open_for(id, true);
            }
        }
    }

    pub fn on_event(&mut self, event: &AppEvent) {
        if let AppEvent::KeyChatChunk(chunk) = event {
            self.test.on_chunk(chunk);
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        self.add.show(ctx, shared);
        self.import.show(ctx, shared);
        self.export.show(ctx, shared, "key_export_modal");
        self.test.show(ctx, shared);
        self.batch_test.show(ctx, shared);
        self.batch_models.show(ctx, shared);
        self.batch_note.show(ctx, shared);
        self.group_manage.show(ctx, shared);
        self.group_picker.show(ctx, shared);
        self.usage_history.show(ctx, shared);
        self.gateway_history
            .show(ctx, shared, "key_gateway_history_modal_global");
        self.kiro_cli
            .show(ctx, shared, "key_cli_connect_modal_global");
    }
}
