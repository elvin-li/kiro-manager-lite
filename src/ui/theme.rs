// Ant Design v4 精确设计令牌与 egui Visuals 映射（1:1 还原 Vue 3 + Ant Design Vue 4）
use crate::types::AppSettings;
use egui::{Color32, CornerRadius, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, Visuals};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagColor {
    Success,
    Warning,
    Error,
    Processing,
    Purple,
    Orange,
    Cyan,
    Default,
}

#[derive(Debug, Clone)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub primary: Color32,
    pub primary_soft: Color32,
    pub primary_hover: Color32,
    pub primary_border: Color32,
    pub primary_bg: Color32,
    pub bg_body: Color32,
    pub bg_sidebar: Color32,
    pub bg_card: Color32,
    pub bg_card_hover: Color32,
    pub bg_block: Color32,
    pub bg_code: Color32,
    pub bg_input: Color32,
    pub bar_off: Color32,
    pub border: Color32,
    pub border_control: Color32,
    pub border_secondary: Color32,
    pub border_subtle: Color32,
    pub fill_hover: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub text_disabled: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
    pub info: Color32,
    pub shadow_color: Color32,
}

impl ThemePalette {
    /// Ant Design 预设 Tag 配色：返回 `(bg, border, fg)`
    pub fn tag(&self, color: TagColor) -> (Color32, Color32, Color32) {
        if !self.is_dark {
            match color {
                TagColor::Success => (
                    Color32::from_rgb(0xf6, 0xff, 0xed),
                    Color32::from_rgb(0xb7, 0xeb, 0x8f),
                    Color32::from_rgb(0x38, 0x9e, 0x0d),
                ),
                TagColor::Warning => (
                    Color32::from_rgb(0xff, 0xfb, 0xe6),
                    Color32::from_rgb(0xff, 0xe5, 0x8f),
                    Color32::from_rgb(0xd4, 0x88, 0x06),
                ),
                TagColor::Error => (
                    Color32::from_rgb(0xff, 0xf2, 0xf0),
                    Color32::from_rgb(0xff, 0xcc, 0xc7),
                    Color32::from_rgb(0xcf, 0x13, 0x22),
                ),
                TagColor::Processing => (
                    Color32::from_rgb(0xe6, 0xf4, 0xff),
                    Color32::from_rgb(0x91, 0xca, 0xff),
                    Color32::from_rgb(0x09, 0x58, 0xd9),
                ),
                TagColor::Purple => (
                    Color32::from_rgb(0xf9, 0xf0, 0xff),
                    Color32::from_rgb(0xd3, 0xad, 0xf7),
                    Color32::from_rgb(0x53, 0x1d, 0xab),
                ),
                TagColor::Orange => (
                    Color32::from_rgb(0xff, 0xf7, 0xe6),
                    Color32::from_rgb(0xff, 0xd5, 0x91),
                    Color32::from_rgb(0xd4, 0x6b, 0x08),
                ),
                TagColor::Cyan => (
                    Color32::from_rgb(0xe6, 0xff, 0xfb),
                    Color32::from_rgb(0x87, 0xe8, 0xde),
                    Color32::from_rgb(0x08, 0x97, 0x9c),
                ),
                TagColor::Default => (
                    Color32::from_rgba_unmultiplied(0, 0, 0, 5),
                    Color32::from_rgb(0xd9, 0xd9, 0xd9),
                    self.text_primary,
                ),
            }
        } else {
            let hue = match color {
                TagColor::Success => Color32::from_rgb(0x52, 0xc4, 0x1a),
                TagColor::Warning => Color32::from_rgb(0xfa, 0xad, 0x14),
                TagColor::Error => Color32::from_rgb(0xff, 0x4d, 0x4f),
                TagColor::Processing => Color32::from_rgb(0x16, 0x77, 0xff),
                TagColor::Purple => Color32::from_rgb(0x92, 0x54, 0xde),
                TagColor::Orange => Color32::from_rgb(0xfa, 0x8c, 0x16),
                TagColor::Cyan => Color32::from_rgb(0x13, 0xc2, 0xc2),
                TagColor::Default => {
                    return (self.bg_block, self.border_control, self.text_primary);
                }
            };
            (
                Color32::from_rgba_unmultiplied(hue.r(), hue.g(), hue.b(), 38),
                Color32::from_rgba_unmultiplied(hue.r(), hue.g(), hue.b(), 89),
                hue,
            )
        }
    }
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

fn mix_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let k = t.clamp(0.0, 1.0);
    let ch = |ca: u8, cb: u8| -> u8 {
        ((ca as f32) * (1.0 - k) + (cb as f32) * k)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(ch(a.r(), b.r()), ch(a.g(), b.g()), ch(a.b(), b.b()))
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
    let primary_hover = mix_color(primary, Color32::WHITE, 0.14);
    let primary_border = mix_color(
        if is_dark {
            Color32::from_rgb(0x1a, 0x1d, 0x23)
        } else {
            Color32::WHITE
        },
        primary,
        if is_dark { 0.45 } else { 0.35 },
    );

    if is_dark {
        let primary_bg = Color32::from_rgba_unmultiplied(primary.r(), primary.g(), primary.b(), 46);
        ThemePalette {
            is_dark: true,
            primary,
            primary_soft: primary_bg,
            primary_hover,
            primary_border,
            primary_bg,
            bg_body: Color32::from_rgb(0x10, 0x12, 0x16),
            bg_sidebar: Color32::from_rgb(0x16, 0x18, 0x1d),
            bg_card: Color32::from_rgb(0x1a, 0x1d, 0x23),
            bg_card_hover: Color32::from_rgb(0x21, 0x25, 0x2d),
            bg_block: Color32::from_rgba_unmultiplied(255, 255, 255, 10),
            bg_code: Color32::from_rgba_unmultiplied(255, 255, 255, 15),
            bg_input: Color32::from_rgb(0x1a, 0x1d, 0x23),
            bar_off: Color32::from_rgba_unmultiplied(255, 255, 255, 31),
            border: Color32::from_rgba_unmultiplied(255, 255, 255, 26),
            border_control: Color32::from_rgb(0x42, 0x42, 0x42),
            border_secondary: Color32::from_rgba_unmultiplied(255, 255, 255, 20),
            border_subtle: Color32::from_rgba_unmultiplied(255, 255, 255, 20),
            fill_hover: Color32::from_rgba_unmultiplied(255, 255, 255, 20),
            text_primary: Color32::from_rgba_unmultiplied(255, 255, 255, 217),
            text_secondary: Color32::from_rgba_unmultiplied(255, 255, 255, 166),
            text_muted: Color32::from_rgba_unmultiplied(255, 255, 255, 115),
            text_disabled: Color32::from_rgba_unmultiplied(255, 255, 255, 64),
            success: Color32::from_rgb(0x49, 0xaa, 0x19),
            warning: Color32::from_rgb(0xd8, 0x96, 0x14),
            danger: Color32::from_rgb(0xdc, 0x44, 0x46),
            info: Color32::from_rgb(0x16, 0x68, 0xdc),
            shadow_color: Color32::from_rgba_unmultiplied(0, 0, 0, 89),
        }
    } else {
        let primary_bg = mix_color(Color32::WHITE, primary, 0.10);
        ThemePalette {
            is_dark: false,
            primary,
            primary_soft: primary_bg,
            primary_hover,
            primary_border,
            primary_bg,
            bg_body: Color32::from_rgb(0xf5, 0xf6, 0xfa),
            bg_sidebar: Color32::from_rgb(0xff, 0xff, 0xff),
            bg_card: Color32::from_rgb(0xff, 0xff, 0xff),
            bg_card_hover: Color32::from_rgb(0xfa, 0xfa, 0xfc),
            bg_block: Color32::from_rgba_unmultiplied(0, 0, 0, 6),
            bg_code: Color32::from_rgba_unmultiplied(0, 0, 0, 10),
            bg_input: Color32::from_rgb(0xff, 0xff, 0xff),
            bar_off: Color32::from_rgba_unmultiplied(0, 0, 0, 26),
            border: Color32::from_rgba_unmultiplied(5, 5, 5, 20),
            border_control: Color32::from_rgb(0xd9, 0xd9, 0xd9),
            border_secondary: Color32::from_rgb(0xf0, 0xf0, 0xf0),
            border_subtle: Color32::from_rgb(0xf0, 0xf0, 0xf0),
            fill_hover: Color32::from_rgba_unmultiplied(0, 0, 0, 15),
            text_primary: Color32::from_rgba_unmultiplied(0, 0, 0, 224),
            text_secondary: Color32::from_rgba_unmultiplied(0, 0, 0, 166),
            text_muted: Color32::from_rgba_unmultiplied(0, 0, 0, 115),
            text_disabled: Color32::from_rgba_unmultiplied(0, 0, 0, 64),
            success: Color32::from_rgb(0x52, 0xc4, 0x1a),
            warning: Color32::from_rgb(0xfa, 0xad, 0x14),
            danger: Color32::from_rgb(0xff, 0x4d, 0x4f),
            info: Color32::from_rgb(0x16, 0x77, 0xff),
            shadow_color: Color32::from_rgba_unmultiplied(0, 0, 0, 20),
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
        offset: [0, 6],
        blur: 16,
        spread: 0,
        color: palette.shadow_color,
    };

    visuals.panel_fill = palette.bg_body;
    visuals.window_fill = palette.bg_card;
    visuals.extreme_bg_color = palette.bg_card;
    visuals.faint_bg_color = palette.bg_block;
    visuals.override_text_color = Some(palette.text_primary);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(
        palette.primary.r(),
        palette.primary.g(),
        palette.primary.b(),
        64,
    );
    visuals.selection.stroke = Stroke::new(1.0, palette.primary);
    visuals.hyperlink_color = palette.primary;
    visuals.warn_fg_color = palette.warning;
    visuals.error_fg_color = palette.danger;

    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.menu_corner_radius = CornerRadius::same(8);
    visuals.window_stroke = Stroke::new(1.0, palette.border);
    visuals.window_shadow = overlay_shadow;
    visuals.popup_shadow = overlay_shadow;
    visuals.slider_trailing_fill = true;

    visuals.widgets.noninteractive.bg_fill = palette.bg_card;
    visuals.widgets.noninteractive.weak_bg_fill = palette.bg_block;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, palette.text_primary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);
    visuals.widgets.noninteractive.expansion = 0.0;

    visuals.widgets.inactive.bg_fill = palette.bg_card;
    visuals.widgets.inactive.weak_bg_fill = palette.bg_card;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, palette.border_control);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, palette.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);
    visuals.widgets.inactive.expansion = 0.0;

    visuals.widgets.hovered.bg_fill = palette.bg_card;
    visuals.widgets.hovered.weak_bg_fill = palette.bg_card;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, palette.primary_hover);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, palette.primary_hover);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = palette.bg_card;
    visuals.widgets.active.weak_bg_fill = palette.bg_card;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, palette.primary);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, palette.primary);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = palette.bg_card;
    visuals.widgets.open.weak_bg_fill = palette.bg_card;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, palette.primary);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, palette.primary);
    visuals.widgets.open.corner_radius = CornerRadius::same(8);
    visuals.widgets.open.expansion = 0.0;

    let mut style = (*ctx.style_of(target_theme)).clone();
    style.visuals = visuals;

    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(16.0, FontFamily::Name("bold".into())),
    );
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(14.0));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(14.0));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(12.0));
    style
        .text_styles
        .insert(TextStyle::Monospace, FontId::monospace(12.0));

    let mut scroll = egui::style::ScrollStyle::floating();
    scroll.bar_width = 6.0;
    scroll.handle_min_length = 60.0;
    style.spacing.scroll = scroll;
    style.spacing.window_margin = Margin::same(16);
    style.spacing.menu_margin = Margin::same(6);
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);

    match settings.component_size.as_str() {
        "small" => {
            style.spacing.button_padding = egui::vec2(7.0, 2.0);
            style.spacing.interact_size.y = 24.0;
        }
        "large" => {
            style.spacing.button_padding = egui::vec2(15.0, 6.0);
            style.spacing.interact_size.y = 40.0;
        }
        _ => {
            style.spacing.button_padding = egui::vec2(15.0, 4.0);
            style.spacing.interact_size.y = 32.0;
        }
    }

    ctx.set_style_of(target_theme, style);
    palette
}
