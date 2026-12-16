// 主题色板与 egui Visuals 映射（严格对齐 styles.css 明暗变量与自定义主色）
use crate::types::AppSettings;
use egui::{Color32, CornerRadius, Stroke, Visuals};

#[derive(Debug, Clone)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub primary: Color32,
    pub primary_soft: Color32,
    pub bg_body: Color32,
    pub bg_sidebar: Color32,
    pub bg_card: Color32,
    pub bg_block: Color32,
    pub bg_code: Color32,
    pub bar_off: Color32,
    pub border: Color32,
    pub text_primary: Color32,
    pub text_muted: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
    pub info: Color32,
}

pub fn parse_hex_color(hex: &str, fallback: Color32) -> Color32 {
    let s = hex.trim().trim_start_matches('#');
    if s.len() != 6 {
        return fallback;
    }
    let Ok(r) = u8::from_str_radix(&s[0..2], 16) else {
        return fallback;
    };
    let Ok(g) = u8::from_str_radix(&s[2..4], 16) else {
        return fallback;
    };
    let Ok(b) = u8::from_str_radix(&s[4..6], 16) else {
        return fallback;
    };
    Color32::from_rgb(r, g, b)
}

pub fn resolve_is_dark(ctx: &egui::Context, theme_mode: &str) -> bool {
    match theme_mode {
        "dark" => true,
        "light" => false,
        _ => ctx.theme() == egui::Theme::Dark,
    }
}

pub fn palette_for(is_dark: bool, primary_hex: &str) -> ThemePalette {
    let primary = parse_hex_color(primary_hex, Color32::from_rgb(0x7c, 0x3a, 0xed));
    let primary_soft = Color32::from_rgba_unmultiplied(primary.r(), primary.g(), primary.b(), 34);
    if is_dark {
        ThemePalette {
            is_dark: true,
            primary,
            primary_soft,
            bg_body: Color32::from_rgb(0x10, 0x12, 0x16),
            bg_sidebar: Color32::from_rgb(0x16, 0x18, 0x1d),
            bg_card: Color32::from_rgb(0x1a, 0x1d, 0x23),
            bg_block: Color32::from_rgb(0x21, 0x25, 0x2d),
            bg_code: Color32::from_rgb(0x24, 0x28, 0x31),
            bar_off: Color32::from_rgba_unmultiplied(255, 255, 255, 32),
            border: Color32::from_rgba_unmultiplied(255, 255, 255, 28),
            text_primary: Color32::from_rgba_unmultiplied(255, 255, 255, 224),
            text_muted: Color32::from_rgba_unmultiplied(255, 255, 255, 128),
            success: Color32::from_rgb(0x52, 0xc4, 0x1a),
            warning: Color32::from_rgb(0xfa, 0xad, 0x14),
            danger: Color32::from_rgb(0xff, 0x4d, 0x4f),
            info: Color32::from_rgb(0x16, 0x77, 0xff),
        }
    } else {
        ThemePalette {
            is_dark: false,
            primary,
            primary_soft,
            bg_body: Color32::from_rgb(0xf5, 0xf6, 0xfa),
            bg_sidebar: Color32::from_rgb(0xff, 0xff, 0xff),
            bg_card: Color32::from_rgb(0xff, 0xff, 0xff),
            bg_block: Color32::from_rgb(0xf1, 0xf3, 0xf7),
            bg_code: Color32::from_rgb(0xed, 0xef, 0xf4),
            bar_off: Color32::from_rgba_unmultiplied(0, 0, 0, 26),
            border: Color32::from_rgba_unmultiplied(5, 5, 5, 26),
            text_primary: Color32::from_rgb(0x1f, 0x23, 0x28),
            text_muted: Color32::from_rgba_unmultiplied(0, 0, 0, 120),
            success: Color32::from_rgb(0x52, 0xc4, 0x1a),
            warning: Color32::from_rgb(0xfa, 0xad, 0x14),
            danger: Color32::from_rgb(0xff, 0x4d, 0x4f),
            info: Color32::from_rgb(0x16, 0x77, 0xff),
        }
    }
}

pub fn apply_theme(ctx: &egui::Context, settings: &AppSettings) -> ThemePalette {
    let is_dark = resolve_is_dark(ctx, &settings.theme_mode);
    let target_theme = if is_dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    };
    ctx.set_theme(target_theme);
    let palette = palette_for(is_dark, &settings.primary_color);

    let mut visuals = if is_dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };

    visuals.panel_fill = palette.bg_body;
    visuals.window_fill = palette.bg_card;
    visuals.extreme_bg_color = palette.bg_code;
    visuals.faint_bg_color = palette.bg_block;
    visuals.override_text_color = Some(palette.text_primary);
    visuals.selection.bg_fill = palette.primary;
    visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.hyperlink_color = palette.primary;
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.window_stroke = Stroke::new(1.0, palette.border);

    visuals.widgets.noninteractive.bg_fill = palette.bg_card;
    visuals.widgets.noninteractive.weak_bg_fill = palette.bg_block;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, palette.text_primary);

    visuals.widgets.inactive.bg_fill = palette.bg_block;
    visuals.widgets.inactive.weak_bg_fill = palette.bg_block;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, palette.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, palette.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(7);

    visuals.widgets.hovered.bg_fill = palette.primary_soft;
    visuals.widgets.hovered.weak_bg_fill = palette.primary_soft;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, palette.primary);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, palette.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(7);

    visuals.widgets.active.bg_fill = palette.primary;
    visuals.widgets.active.weak_bg_fill = palette.primary;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, palette.primary);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(7);

    let mut style = (*ctx.style_of(target_theme)).clone();
    style.visuals = visuals;

    match settings.component_size.as_str() {
        "small" => {
            style.spacing.button_padding = egui::vec2(8.0, 4.0);
            style.spacing.interact_size.y = 24.0;
            style.spacing.item_spacing = egui::vec2(6.0, 6.0);
        }
        "middle" => {
            style.spacing.button_padding = egui::vec2(10.0, 5.0);
            style.spacing.interact_size.y = 28.0;
            style.spacing.item_spacing = egui::vec2(8.0, 7.0);
        }
        _ => {
            style.spacing.button_padding = egui::vec2(12.0, 6.0);
            style.spacing.interact_size.y = 30.0;
            style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        }
    }

    ctx.set_style_of(target_theme, style);
    palette
}
