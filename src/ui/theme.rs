// 主题色板与 egui Visuals 映射（现代桌面级高对比明暗设计令牌与字体排版）
use crate::types::AppSettings;
use egui::{Color32, CornerRadius, FontId, Margin, Shadow, Stroke, TextStyle, Visuals};

#[derive(Debug, Clone)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub primary: Color32,
    pub primary_soft: Color32,
    pub primary_hover: Color32,
    pub primary_border: Color32,
    pub bg_body: Color32,
    pub bg_sidebar: Color32,
    pub bg_card: Color32,
    pub bg_card_hover: Color32,
    pub bg_block: Color32,
    pub bg_code: Color32,
    pub bg_input: Color32,
    pub bar_off: Color32,
    pub border: Color32,
    pub border_subtle: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
    pub info: Color32,
    pub shadow_color: Color32,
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

fn shift_color(c: Color32, amount: i16) -> Color32 {
    let clamp = |v: i16| v.clamp(0, 255) as u8;
    Color32::from_rgb(
        clamp(c.r() as i16 + amount),
        clamp(c.g() as i16 + amount),
        clamp(c.b() as i16 + amount),
    )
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
    let primary_soft = Color32::from_rgba_unmultiplied(primary.r(), primary.g(), primary.b(), 32);
    let primary_border = Color32::from_rgba_unmultiplied(primary.r(), primary.g(), primary.b(), 105);
    if is_dark {
        ThemePalette {
            is_dark: true,
            primary,
            primary_soft,
            primary_hover: shift_color(primary, 18),
            primary_border,
            bg_body: Color32::from_rgb(0x0c, 0x0e, 0x12),
            bg_sidebar: Color32::from_rgb(0x11, 0x14, 0x1a),
            bg_card: Color32::from_rgb(0x16, 0x1a, 0x22),
            bg_card_hover: Color32::from_rgb(0x1c, 0x21, 0x2b),
            bg_block: Color32::from_rgb(0x1e, 0x23, 0x2e),
            bg_code: Color32::from_rgb(0x12, 0x15, 0x1c),
            bg_input: Color32::from_rgb(0x13, 0x17, 0x20),
            bar_off: Color32::from_rgba_unmultiplied(255, 255, 255, 26),
            border: Color32::from_rgba_unmultiplied(255, 255, 255, 24),
            border_subtle: Color32::from_rgba_unmultiplied(255, 255, 255, 14),
            text_primary: Color32::from_rgb(0xf1, 0xf5, 0xf9),
            text_secondary: Color32::from_rgb(0xcb, 0xd5, 0xe1),
            text_muted: Color32::from_rgb(0x8b, 0x95, 0xa7),
            success: Color32::from_rgb(0x22, 0xc5, 0x5e),
            warning: Color32::from_rgb(0xf5, 0x9e, 0x0b),
            danger: Color32::from_rgb(0xef, 0x44, 0x44),
            info: Color32::from_rgb(0x3b, 0x82, 0xf6),
            shadow_color: Color32::from_rgba_unmultiplied(0, 0, 0, 100),
        }
    } else {
        ThemePalette {
            is_dark: false,
            primary,
            primary_soft,
            primary_hover: shift_color(primary, -18),
            primary_border,
            bg_body: Color32::from_rgb(0xf4, 0xf6, 0xfb),
            bg_sidebar: Color32::from_rgb(0xff, 0xff, 0xff),
            bg_card: Color32::from_rgb(0xff, 0xff, 0xff),
            bg_card_hover: Color32::from_rgb(0xf9, 0xfa, 0xfd),
            bg_block: Color32::from_rgb(0xee, 0xf1, 0xf7),
            bg_code: Color32::from_rgb(0xf1, 0xf4, 0xf9),
            bg_input: Color32::from_rgb(0xff, 0xff, 0xff),
            bar_off: Color32::from_rgba_unmultiplied(15, 23, 42, 20),
            border: Color32::from_rgba_unmultiplied(15, 23, 42, 24),
            border_subtle: Color32::from_rgba_unmultiplied(15, 23, 42, 14),
            text_primary: Color32::from_rgb(0x0f, 0x17, 0x2a),
            text_secondary: Color32::from_rgb(0x47, 0x55, 0x69),
            text_muted: Color32::from_rgb(0x64, 0x74, 0x8b),
            success: Color32::from_rgb(0x16, 0xa3, 0x4a),
            warning: Color32::from_rgb(0xd9, 0x77, 0x06),
            danger: Color32::from_rgb(0xdc, 0x26, 0x26),
            info: Color32::from_rgb(0x25, 0x63, 0xeb),
            shadow_color: Color32::from_rgba_unmultiplied(15, 23, 42, 24),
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

    let overlay_shadow = Shadow {
        offset: [0, 8],
        blur: 22,
        spread: 0,
        color: palette.shadow_color,
    };

    visuals.panel_fill = palette.bg_body;
    visuals.window_fill = palette.bg_card;
    visuals.extreme_bg_color = palette.bg_input;
    visuals.faint_bg_color = palette.bg_block;
    visuals.override_text_color = Some(palette.text_primary);
    visuals.selection.bg_fill = palette.primary;
    visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.hyperlink_color = palette.primary;
    visuals.warn_fg_color = palette.warning;
    visuals.error_fg_color = palette.danger;

    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.menu_corner_radius = CornerRadius::same(10);
    visuals.window_stroke = Stroke::new(1.0, palette.border);
    visuals.window_shadow = overlay_shadow;
    visuals.popup_shadow = overlay_shadow;
    visuals.slider_trailing_fill = true;

    let ctrl_inactive_fill = if is_dark {
        palette.bg_block
    } else {
        palette.bg_card
    };

    visuals.widgets.noninteractive.bg_fill = palette.bg_card;
    visuals.widgets.noninteractive.weak_bg_fill = palette.bg_block;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.border_subtle);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, palette.text_primary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);
    visuals.widgets.noninteractive.expansion = 0.0;

    visuals.widgets.inactive.bg_fill = ctrl_inactive_fill;
    visuals.widgets.inactive.weak_bg_fill = ctrl_inactive_fill;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, palette.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, palette.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);
    visuals.widgets.inactive.expansion = 0.0;

    visuals.widgets.hovered.bg_fill = palette.bg_card_hover;
    visuals.widgets.hovered.weak_bg_fill = palette.bg_card_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, palette.primary_border);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, palette.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = palette.primary;
    visuals.widgets.active.weak_bg_fill = palette.primary;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, palette.primary);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = palette.primary_soft;
    visuals.widgets.open.weak_bg_fill = palette.primary_soft;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, palette.primary_border);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, palette.primary);
    visuals.widgets.open.corner_radius = CornerRadius::same(8);
    visuals.widgets.open.expansion = 0.0;

    let mut style = (*ctx.style_of(target_theme)).clone();
    style.visuals = visuals;

    style
        .text_styles
        .insert(TextStyle::Heading, FontId::proportional(18.0));
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(13.5));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(13.0));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(11.5));
    style
        .text_styles
        .insert(TextStyle::Monospace, FontId::monospace(12.5));

    style.spacing.scroll = egui::style::ScrollStyle::floating();
    style.spacing.window_margin = Margin::same(16);
    style.spacing.menu_margin = Margin::same(6);

    match settings.component_size.as_str() {
        "small" => {
            style.spacing.button_padding = egui::vec2(10.0, 5.0);
            style.spacing.interact_size.y = 26.0;
            style.spacing.item_spacing = egui::vec2(6.0, 6.0);
        }
        "middle" => {
            style.spacing.button_padding = egui::vec2(12.0, 6.0);
            style.spacing.interact_size.y = 30.0;
            style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        }
        _ => {
            style.spacing.button_padding = egui::vec2(14.0, 7.0);
            style.spacing.interact_size.y = 32.0;
            style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        }
    }

    ctx.set_style_of(target_theme, style);
    palette
}
