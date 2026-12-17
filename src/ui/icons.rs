// 纯矢量 Painter 图标引擎：零纹理内存占用、Ant Design Outlined 细线几何美学
use crate::ui::theme::ThemePalette;
use egui::{pos2, vec2, Color32, CornerRadius, Rect, RichText, Sense, Shape, Stroke, Vec2};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Home,
    Users,
    Key,
    Globe,
    Wrench,
    FileText,
    Settings,
    Info,
    Sun,
    Moon,
    SidebarCollapse,
    SidebarExpand,
    Sparkles,
    Refresh,
    Search,
    Plus,
    Trash,
    Copy,
    Folder,
    Download,
    ExternalLink,
    Zap,
    Shield,
    Check,
    AlertTriangle,
    Terminal,
    ChevronRight,
    Server,
    Clock,
    Sliders,
    Activity,
    CloudServer,
    ChevronDown,
    ChevronUp,
    Filter,
    Appstore,
    CompactGrid,
    List,
    SortDesc,
    SortAsc,
    Eye,
    EyeOff,
    FileSearch,
    Upload,
    Calendar,
    Power,
    Swap,
    Edit,
    Login,
    TrendUp,
    BarChart,
    CheckCircleFilled,
    ExclamationCircleFilled,
    InfoCircleFilled,
}

/// 在指定矩形内绘制居中矢量图标
pub fn paint_icon(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let side = rect.width().min(rect.height());
    if side <= 2.0 {
        return;
    }
    let c = rect.center();
    let s = side;
    let pt = |nx: f32, ny: f32| pos2(c.x + (nx - 0.5) * s, c.y + (ny - 0.5) * s);
    let sw = (side / 14.0 * 1.25).clamp(1.0, 1.8);
    let stroke = Stroke::new(sw, color);

    match icon {
        Icon::Home => {
            // Roof + body
            painter.add(Shape::line(
                vec![pt(0.14, 0.46), pt(0.50, 0.16), pt(0.86, 0.46)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![
                    pt(0.24, 0.42),
                    pt(0.24, 0.84),
                    pt(0.76, 0.84),
                    pt(0.76, 0.42),
                ],
                stroke,
            ));
            painter.line_segment([pt(0.42, 0.84), pt(0.42, 0.58)], stroke);
            painter.line_segment([pt(0.58, 0.84), pt(0.58, 0.58)], stroke);
            painter.line_segment([pt(0.42, 0.58), pt(0.58, 0.58)], stroke);
        }
        Icon::Users => {
            painter.circle_stroke(pt(0.38, 0.34), s * 0.14, stroke);
            painter.add(Shape::line(
                vec![
                    pt(0.14, 0.82),
                    pt(0.18, 0.64),
                    pt(0.38, 0.58),
                    pt(0.58, 0.64),
                    pt(0.62, 0.82),
                ],
                stroke,
            ));
            painter.circle_stroke(pt(0.68, 0.38), s * 0.11, stroke);
            painter.add(Shape::line(
                vec![pt(0.66, 0.58), pt(0.82, 0.64), pt(0.86, 0.82)],
                stroke,
            ));
        }
        Icon::Key => {
            painter.circle_stroke(pt(0.32, 0.66), s * 0.17, stroke);
            painter.line_segment([pt(0.44, 0.54), pt(0.84, 0.16)], stroke);
            painter.line_segment([pt(0.74, 0.26), pt(0.84, 0.36)], stroke);
            painter.line_segment([pt(0.62, 0.38), pt(0.70, 0.46)], stroke);
        }
        Icon::Globe => {
            let r = s * 0.36;
            painter.circle_stroke(c, r, stroke);
            painter.line_segment([pt(0.14, 0.50), pt(0.86, 0.50)], stroke);
            painter.line_segment([pt(0.50, 0.14), pt(0.50, 0.86)], stroke);
            painter.add(Shape::line(
                vec![pt(0.50, 0.14), pt(0.32, 0.50), pt(0.50, 0.86)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![pt(0.50, 0.14), pt(0.68, 0.50), pt(0.50, 0.86)],
                stroke,
            ));
        }
        Icon::Wrench => {
            // Ant ToolOutlined: angled handle + open-jaw wrench head
            painter.line_segment([pt(0.18, 0.82), pt(0.56, 0.44)], Stroke::new(sw * 1.25, color));
            painter.add(Shape::line(
                vec![
                    pt(0.54, 0.46),
                    pt(0.46, 0.30),
                    pt(0.56, 0.16),
                    pt(0.68, 0.22),
                    pt(0.62, 0.34),
                    pt(0.70, 0.40),
                    pt(0.82, 0.32),
                    pt(0.86, 0.46),
                    pt(0.72, 0.56),
                    pt(0.56, 0.48),
                ],
                stroke,
            ));
        }
        Icon::FileText => {
            let r = Rect::from_min_max(pt(0.22, 0.14), pt(0.78, 0.86));
            painter.rect_stroke(r, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.line_segment([pt(0.34, 0.36), pt(0.66, 0.36)], stroke);
            painter.line_segment([pt(0.34, 0.52), pt(0.66, 0.52)], stroke);
            painter.line_segment([pt(0.34, 0.68), pt(0.54, 0.68)], stroke);
        }
        Icon::Settings => {
            painter.circle_stroke(c, s * 0.13, stroke);
            let mut pts = Vec::with_capacity(25);
            let teeth = 6;
            let steps = teeth * 4;
            for i in 0..=steps {
                let t = i as f32 / steps as f32 * std::f32::consts::TAU;
                let phase = i % 4;
                let r = if phase == 0 || phase == 1 { s * 0.40 } else { s * 0.29 };
                pts.push(c + vec2(t.cos(), t.sin()) * r);
            }
            painter.add(Shape::line(pts, stroke));
        }
        Icon::Sliders => {
            for (y, x_knob) in [(0.26, 0.36), (0.50, 0.66), (0.74, 0.44)] {
                painter.line_segment([pt(0.14, y), pt(0.86, y)], stroke);
                painter.circle_filled(pt(x_knob, y), s * 0.08, color);
            }
        }
        Icon::Info => {
            painter.circle_stroke(c, s * 0.36, stroke);
            painter.circle_filled(pt(0.50, 0.33), sw * 0.75, color);
            painter.line_segment([pt(0.50, 0.46), pt(0.50, 0.69)], stroke);
        }
        Icon::Sun => {
            painter.circle_stroke(c, s * 0.18, stroke);
            for k in 0..8 {
                let a = (k as f32) * std::f32::consts::FRAC_PI_4;
                let p0 = c + vec2(a.cos(), a.sin()) * (s * 0.28);
                let p1 = c + vec2(a.cos(), a.sin()) * (s * 0.38);
                painter.line_segment([p0, p1], stroke);
            }
        }
        Icon::Moon => {
            // Smooth circular crescent arc
            let mut pts = Vec::with_capacity(28);
            let outer_r = s * 0.34;
            let a0 = -std::f32::consts::FRAC_PI_2 + 0.35;
            let a1 = std::f32::consts::PI - 0.15;
            for i in 0..=14 {
                let t = i as f32 / 14.0;
                let a = egui::lerp(a0..=a1, t);
                pts.push(c + vec2(a.cos(), a.sin()) * outer_r);
            }
            let ic = c + vec2(s * 0.14, -s * 0.14);
            let inner_r = s * 0.26;
            let b0 = std::f32::consts::PI * 0.72;
            let b1 = -std::f32::consts::FRAC_PI_2 + 0.75;
            for i in 0..=10 {
                let t = i as f32 / 10.0;
                let b = egui::lerp(b0..=b1, t);
                pts.push(ic + vec2(b.cos(), b.sin()) * inner_r);
            }
            if let Some(&first) = pts.first() {
                pts.push(first);
            }
            painter.add(Shape::line(pts, stroke));
        }
        Icon::SidebarCollapse => {
            let box_r = Rect::from_min_max(pt(0.14, 0.18), pt(0.86, 0.82));
            painter.rect_stroke(box_r, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.line_segment([pt(0.38, 0.18), pt(0.38, 0.82)], stroke);
            painter.add(Shape::line(
                vec![pt(0.68, 0.38), pt(0.54, 0.50), pt(0.68, 0.62)],
                stroke,
            ));
        }
        Icon::SidebarExpand => {
            let box_r = Rect::from_min_max(pt(0.14, 0.18), pt(0.86, 0.82));
            painter.rect_stroke(box_r, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.line_segment([pt(0.38, 0.18), pt(0.38, 0.82)], stroke);
            painter.add(Shape::line(
                vec![pt(0.56, 0.38), pt(0.70, 0.50), pt(0.56, 0.62)],
                stroke,
            ));
        }
        Icon::Sparkles => {
            painter.add(Shape::line(
                vec![
                    pt(0.46, 0.14),
                    pt(0.54, 0.42),
                    pt(0.82, 0.50),
                    pt(0.54, 0.58),
                    pt(0.46, 0.86),
                    pt(0.38, 0.58),
                    pt(0.12, 0.50),
                    pt(0.38, 0.42),
                    pt(0.46, 0.14),
                ],
                stroke,
            ));
            painter.line_segment([pt(0.76, 0.16), pt(0.76, 0.30)], stroke);
            painter.line_segment([pt(0.69, 0.23), pt(0.83, 0.23)], stroke);
        }
        Icon::Refresh => {
            let r = s * 0.32;
            let pts: Vec<_> = (0..=14)
                .map(|i| {
                    let a = -0.3 + (i as f32 / 14.0) * 5.2;
                    c + vec2(a.cos(), a.sin()) * r
                })
                .collect();
            painter.add(Shape::line(pts, stroke));
            painter.add(Shape::line(
                vec![pt(0.66, 0.22), pt(0.82, 0.28), pt(0.72, 0.44)],
                stroke,
            ));
        }
        Icon::Search => {
            painter.circle_stroke(pt(0.43, 0.43), s * 0.24, stroke);
            painter.line_segment([pt(0.61, 0.61), pt(0.84, 0.84)], stroke);
        }
        Icon::Plus => {
            painter.line_segment([pt(0.50, 0.20), pt(0.50, 0.80)], stroke);
            painter.line_segment([pt(0.20, 0.50), pt(0.80, 0.50)], stroke);
        }
        Icon::Trash => {
            painter.line_segment([pt(0.20, 0.28), pt(0.80, 0.28)], stroke);
            painter.line_segment([pt(0.38, 0.18), pt(0.62, 0.18)], stroke);
            painter.add(Shape::line(
                vec![
                    pt(0.28, 0.28),
                    pt(0.32, 0.82),
                    pt(0.68, 0.82),
                    pt(0.72, 0.28),
                ],
                stroke,
            ));
            painter.line_segment([pt(0.44, 0.42), pt(0.44, 0.68)], stroke);
            painter.line_segment([pt(0.56, 0.42), pt(0.56, 0.68)], stroke);
        }
        Icon::Copy => {
            let front = Rect::from_min_max(pt(0.34, 0.34), pt(0.82, 0.82));
            painter.rect_stroke(front, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.add(Shape::line(
                vec![pt(0.34, 0.64), pt(0.18, 0.64), pt(0.18, 0.18), pt(0.64, 0.18), pt(0.64, 0.34)],
                stroke,
            ));
        }
        Icon::Folder => {
            painter.add(Shape::line(
                vec![
                    pt(0.16, 0.26),
                    pt(0.42, 0.26),
                    pt(0.50, 0.36),
                    pt(0.84, 0.36),
                    pt(0.84, 0.78),
                    pt(0.16, 0.78),
                    pt(0.16, 0.26),
                ],
                stroke,
            ));
        }
        Icon::Download => {
            painter.line_segment([pt(0.50, 0.18), pt(0.50, 0.64)], stroke);
            painter.add(Shape::line(
                vec![pt(0.32, 0.46), pt(0.50, 0.64), pt(0.68, 0.46)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![pt(0.20, 0.68), pt(0.20, 0.82), pt(0.80, 0.82), pt(0.80, 0.68)],
                stroke,
            ));
        }
        Icon::ExternalLink => {
            painter.add(Shape::line(
                vec![
                    pt(0.52, 0.24),
                    pt(0.20, 0.24),
                    pt(0.20, 0.80),
                    pt(0.76, 0.80),
                    pt(0.76, 0.48),
                ],
                stroke,
            ));
            painter.line_segment([pt(0.46, 0.54), pt(0.82, 0.18)], stroke);
            painter.add(Shape::line(
                vec![pt(0.60, 0.18), pt(0.82, 0.18), pt(0.82, 0.40)],
                stroke,
            ));
        }
        Icon::Zap => {
            painter.add(Shape::line(
                vec![
                    pt(0.56, 0.14),
                    pt(0.22, 0.54),
                    pt(0.48, 0.54),
                    pt(0.42, 0.86),
                    pt(0.78, 0.46),
                    pt(0.52, 0.46),
                    pt(0.56, 0.14),
                ],
                stroke,
            ));
        }
        Icon::Shield => {
            painter.add(Shape::line(
                vec![
                    pt(0.50, 0.14),
                    pt(0.80, 0.26),
                    pt(0.78, 0.54),
                    pt(0.50, 0.86),
                    pt(0.22, 0.54),
                    pt(0.20, 0.26),
                    pt(0.50, 0.14),
                ],
                stroke,
            ));
        }
        Icon::Check => {
            painter.add(Shape::line(
                vec![pt(0.20, 0.52), pt(0.42, 0.74), pt(0.82, 0.28)],
                stroke,
            ));
        }
        Icon::AlertTriangle => {
            painter.add(Shape::line(
                vec![
                    pt(0.50, 0.16),
                    pt(0.86, 0.80),
                    pt(0.14, 0.80),
                    pt(0.50, 0.16),
                ],
                stroke,
            ));
            painter.line_segment([pt(0.50, 0.40), pt(0.50, 0.58)], stroke);
            painter.circle_filled(pt(0.50, 0.69), sw * 0.7, color);
        }
        Icon::Terminal => {
            let box_r = Rect::from_min_max(pt(0.14, 0.20), pt(0.86, 0.80));
            painter.rect_stroke(box_r, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.add(Shape::line(
                vec![pt(0.26, 0.40), pt(0.40, 0.52), pt(0.26, 0.64)],
                stroke,
            ));
            painter.line_segment([pt(0.48, 0.64), pt(0.70, 0.64)], stroke);
        }
        Icon::ChevronRight => {
            painter.add(Shape::line(
                vec![pt(0.36, 0.24), pt(0.66, 0.50), pt(0.36, 0.76)],
                stroke,
            ));
        }
        Icon::Server => {
            let top = Rect::from_min_max(pt(0.16, 0.20), pt(0.84, 0.44));
            let bot = Rect::from_min_max(pt(0.16, 0.56), pt(0.84, 0.80));
            painter.rect_stroke(top, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.rect_stroke(bot, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.circle_filled(pt(0.30, 0.32), sw * 0.7, color);
            painter.circle_filled(pt(0.30, 0.68), sw * 0.7, color);
        }
        Icon::Clock => {
            painter.circle_stroke(c, s * 0.36, stroke);
            painter.add(Shape::line(
                vec![pt(0.50, 0.28), pt(0.50, 0.52), pt(0.66, 0.60)],
                stroke,
            ));
        }
        Icon::Activity => {
            painter.add(Shape::line(
                vec![
                    pt(0.12, 0.52),
                    pt(0.30, 0.52),
                    pt(0.42, 0.22),
                    pt(0.58, 0.78),
                    pt(0.70, 0.52),
                    pt(0.88, 0.52),
                ],
                stroke,
            ));
        }
        Icon::CloudServer => {
            let top = Rect::from_min_max(pt(0.14, 0.18), pt(0.86, 0.46));
            let bot = Rect::from_min_max(pt(0.14, 0.54), pt(0.86, 0.82));
            painter.rect_stroke(top, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.rect_stroke(bot, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.circle_filled(pt(0.28, 0.32), sw * 0.7, color);
            painter.circle_filled(pt(0.28, 0.68), sw * 0.7, color);
            painter.line_segment([pt(0.44, 0.32), pt(0.72, 0.32)], stroke);
            painter.line_segment([pt(0.44, 0.68), pt(0.72, 0.68)], stroke);
        }
        Icon::ChevronDown => {
            painter.add(Shape::line(
                vec![pt(0.20, 0.35), pt(0.50, 0.65), pt(0.80, 0.35)],
                stroke,
            ));
        }
        Icon::ChevronUp => {
            painter.add(Shape::line(
                vec![pt(0.20, 0.65), pt(0.50, 0.35), pt(0.80, 0.65)],
                stroke,
            ));
        }
        Icon::Filter => {
            painter.add(Shape::line(
                vec![
                    pt(0.16, 0.22),
                    pt(0.84, 0.22),
                    pt(0.58, 0.54),
                    pt(0.58, 0.82),
                    pt(0.42, 0.74),
                    pt(0.42, 0.54),
                    pt(0.16, 0.22),
                ],
                stroke,
            ));
        }
        Icon::Appstore => {
            for r in [
                Rect::from_min_max(pt(0.16, 0.16), pt(0.44, 0.44)),
                Rect::from_min_max(pt(0.56, 0.16), pt(0.84, 0.44)),
                Rect::from_min_max(pt(0.16, 0.56), pt(0.44, 0.84)),
                Rect::from_min_max(pt(0.56, 0.56), pt(0.84, 0.84)),
            ] {
                painter.rect_stroke(r, CornerRadius::same(1), stroke, egui::StrokeKind::Inside);
            }
        }
        Icon::CompactGrid => {
            for (y0, y1) in [(0.16, 0.32), (0.42, 0.58), (0.68, 0.84)] {
                painter.rect_stroke(
                    Rect::from_min_max(pt(0.14, y0), pt(0.45, y1)),
                    CornerRadius::same(1),
                    stroke,
                    egui::StrokeKind::Inside,
                );
                painter.rect_stroke(
                    Rect::from_min_max(pt(0.55, y0), pt(0.86, y1)),
                    CornerRadius::same(1),
                    stroke,
                    egui::StrokeKind::Inside,
                );
            }
        }
        Icon::List => {
            for y in [0.28, 0.50, 0.72] {
                painter.circle_filled(pt(0.20, y), sw * 0.7, color);
                painter.line_segment([pt(0.34, y), pt(0.84, y)], stroke);
            }
        }
        Icon::SortDesc => {
            painter.line_segment([pt(0.16, 0.28), pt(0.54, 0.28)], stroke);
            painter.line_segment([pt(0.16, 0.50), pt(0.44, 0.50)], stroke);
            painter.line_segment([pt(0.16, 0.72), pt(0.34, 0.72)], stroke);
            painter.line_segment([pt(0.72, 0.20), pt(0.72, 0.80)], stroke);
            painter.add(Shape::line(
                vec![pt(0.58, 0.64), pt(0.72, 0.80), pt(0.86, 0.64)],
                stroke,
            ));
        }
        Icon::SortAsc => {
            painter.line_segment([pt(0.16, 0.28), pt(0.34, 0.28)], stroke);
            painter.line_segment([pt(0.16, 0.50), pt(0.44, 0.50)], stroke);
            painter.line_segment([pt(0.16, 0.72), pt(0.54, 0.72)], stroke);
            painter.line_segment([pt(0.72, 0.20), pt(0.72, 0.80)], stroke);
            painter.add(Shape::line(
                vec![pt(0.58, 0.36), pt(0.72, 0.20), pt(0.86, 0.36)],
                stroke,
            ));
        }
        Icon::Eye => {
            painter.add(Shape::line(
                vec![
                    pt(0.12, 0.50),
                    pt(0.28, 0.30),
                    pt(0.50, 0.24),
                    pt(0.72, 0.30),
                    pt(0.88, 0.50),
                    pt(0.72, 0.70),
                    pt(0.50, 0.76),
                    pt(0.28, 0.70),
                    pt(0.12, 0.50),
                ],
                stroke,
            ));
            painter.circle_stroke(c, s * 0.13, stroke);
        }
        Icon::EyeOff => {
            painter.add(Shape::line(
                vec![
                    pt(0.12, 0.50),
                    pt(0.28, 0.30),
                    pt(0.50, 0.24),
                    pt(0.72, 0.30),
                    pt(0.88, 0.50),
                    pt(0.72, 0.70),
                    pt(0.50, 0.76),
                    pt(0.28, 0.70),
                    pt(0.12, 0.50),
                ],
                stroke,
            ));
            painter.circle_stroke(c, s * 0.12, stroke);
            painter.line_segment([pt(0.18, 0.82), pt(0.82, 0.18)], stroke);
        }
        Icon::FileSearch => {
            let r = Rect::from_min_max(pt(0.18, 0.14), pt(0.74, 0.86));
            painter.rect_stroke(r, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.line_segment([pt(0.30, 0.34), pt(0.60, 0.34)], stroke);
            painter.line_segment([pt(0.30, 0.50), pt(0.50, 0.50)], stroke);
            painter.circle_stroke(pt(0.66, 0.66), s * 0.14, stroke);
            painter.line_segment([pt(0.76, 0.76), pt(0.88, 0.88)], stroke);
        }
        Icon::Upload => {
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
        Icon::Calendar => {
            let r = Rect::from_min_max(pt(0.16, 0.24), pt(0.84, 0.84));
            painter.rect_stroke(r, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.line_segment([pt(0.16, 0.42), pt(0.84, 0.42)], stroke);
            painter.line_segment([pt(0.34, 0.14), pt(0.34, 0.30)], stroke);
            painter.line_segment([pt(0.66, 0.14), pt(0.66, 0.30)], stroke);
        }
        Icon::Power => {
            let mut pts = Vec::with_capacity(20);
            let r = s * 0.32;
            let a0 = -std::f32::consts::FRAC_PI_2 + 0.55;
            let a1 = 1.5 * std::f32::consts::PI - 0.55;
            for i in 0..=18 {
                let a = egui::lerp(a0..=a1, i as f32 / 18.0);
                pts.push(c + vec2(a.cos(), a.sin()) * r);
            }
            painter.add(Shape::line(pts, stroke));
            painter.line_segment([pt(0.50, 0.14), pt(0.50, 0.48)], stroke);
        }
        Icon::Swap => {
            painter.line_segment([pt(0.18, 0.36), pt(0.82, 0.36)], stroke);
            painter.add(Shape::line(vec![pt(0.66, 0.22), pt(0.82, 0.36)], stroke));
            painter.line_segment([pt(0.18, 0.64), pt(0.82, 0.64)], stroke);
            painter.add(Shape::line(vec![pt(0.34, 0.78), pt(0.18, 0.64)], stroke));
        }
        Icon::Edit => {
            painter.add(Shape::line(
                vec![
                    pt(0.20, 0.64),
                    pt(0.20, 0.80),
                    pt(0.36, 0.80),
                    pt(0.80, 0.36),
                    pt(0.64, 0.20),
                    pt(0.20, 0.64),
                ],
                stroke,
            ));
            painter.line_segment([pt(0.20, 0.86), pt(0.84, 0.86)], stroke);
        }
        Icon::Login => {
            painter.add(Shape::line(
                vec![pt(0.50, 0.18), pt(0.82, 0.18), pt(0.82, 0.82), pt(0.50, 0.82)],
                stroke,
            ));
            painter.line_segment([pt(0.16, 0.50), pt(0.62, 0.50)], stroke);
            painter.add(Shape::line(
                vec![pt(0.46, 0.34), pt(0.62, 0.50), pt(0.46, 0.66)],
                stroke,
            ));
        }
        Icon::TrendUp => {
            painter.add(Shape::line(
                vec![pt(0.14, 0.74), pt(0.40, 0.48), pt(0.56, 0.62), pt(0.84, 0.26)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![pt(0.66, 0.26), pt(0.84, 0.26), pt(0.84, 0.44)],
                stroke,
            ));
        }
        Icon::BarChart => {
            painter.line_segment([pt(0.14, 0.82), pt(0.86, 0.82)], stroke);
            painter.line_segment([pt(0.28, 0.82), pt(0.28, 0.54)], Stroke::new(sw * 1.4, color));
            painter.line_segment([pt(0.50, 0.82), pt(0.50, 0.26)], Stroke::new(sw * 1.4, color));
            painter.line_segment([pt(0.72, 0.82), pt(0.72, 0.42)], Stroke::new(sw * 1.4, color));
        }
        Icon::CheckCircleFilled => {
            painter.circle_filled(c, s * 0.44, color);
            let wstroke = Stroke::new((sw * 1.15).clamp(1.2, 2.0), Color32::WHITE);
            painter.add(Shape::line(
                vec![pt(0.28, 0.52), pt(0.44, 0.68), pt(0.74, 0.34)],
                wstroke,
            ));
        }
        Icon::ExclamationCircleFilled => {
            painter.circle_filled(c, s * 0.44, color);
            let wstroke = Stroke::new((sw * 1.25).clamp(1.3, 2.2), Color32::WHITE);
            painter.line_segment([pt(0.50, 0.26), pt(0.50, 0.54)], wstroke);
            painter.circle_filled(pt(0.50, 0.71), (sw * 0.75).clamp(0.9, 1.5), Color32::WHITE);
        }
        Icon::InfoCircleFilled => {
            painter.circle_filled(c, s * 0.44, color);
            let wstroke = Stroke::new((sw * 1.25).clamp(1.3, 2.2), Color32::WHITE);
            painter.circle_filled(pt(0.50, 0.30), (sw * 0.75).clamp(0.9, 1.5), Color32::WHITE);
            painter.line_segment([pt(0.50, 0.44), pt(0.50, 0.72)], wstroke);
        }
    }
}

pub fn draw_icon(ui: &mut egui::Ui, icon: Icon, size: f32, color: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_icon(ui.painter(), rect, icon, color);
    }
    resp
}

pub fn icon_badge(ui: &mut egui::Ui, icon: Icon, color: Color32, box_size: f32) {
    let icon_sz = (box_size * 0.6).clamp(13.0, 18.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(icon_sz), Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_icon(ui.painter(), rect, icon, color);
    }
}

pub fn icon_label_button(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    palette: &ThemePalette,
    primary: bool,
) -> egui::Response {
    let icon_sz = 14.0;
    let gap = if label.is_empty() { 0.0 } else { 6.0 };
    let font = egui::FontId::proportional(14.0);
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        font.clone(),
        if primary {
            Color32::WHITE
        } else {
            palette.text_primary
        },
    );
    let pad_x = if label.is_empty() { 9.0 } else { 15.0 };
    let w = pad_x * 2.0 + icon_sz + gap + galley.size().x;
    let h = 32.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        let (fill, border, fg) = if primary {
            let col = if hovered {
                palette.primary_hover
            } else {
                palette.primary
            };
            (col, col, Color32::WHITE)
        } else {
            (
                palette.bg_card,
                if hovered {
                    palette.primary_hover
                } else {
                    palette.border_control
                },
                if hovered {
                    palette.primary_hover
                } else {
                    palette.text_primary
                },
            )
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(8),
            fill,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        let icon_rect = Rect::from_min_size(
            pos2(rect.min.x + pad_x, rect.center().y - icon_sz * 0.5),
            Vec2::splat(icon_sz),
        );
        paint_icon(ui.painter(), icon_rect, icon, fg);
        if !label.is_empty() {
            let text_galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
            ui.painter().galley(
                pos2(
                    icon_rect.max.x + gap,
                    rect.center().y - text_galley.size().y * 0.5,
                ),
                text_galley,
                fg,
            );
        }
    }
    resp
}

pub fn muted_rich(text: &str, palette: &ThemePalette) -> RichText {
    RichText::new(text).size(12.0).color(palette.text_muted)
}
