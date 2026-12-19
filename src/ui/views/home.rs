// 主页视图：问候横幅、5 项凭据统计卡、双栏额度统计、当前使用（IDE / CLI / 网关 API Key）
use crate::events::{toast, AppEvent};
use crate::i18n::{t, t_fmt, tr};
use crate::kiro::auth::read_kiro_auth_token;
use crate::kiro::cli_auth::read_kiro_cli_active;
use crate::runtime::spawn;
use crate::store::{
    get_account_data, get_account_data_arc, get_key_data, get_settings, set_account_data,
};
use crate::types::{
    is_account_trashed, is_key_trashed, Account, AccountGroup, AppSettings, KeyEntry, KiroCliActive,
};
use crate::ui::helpers::{
    display_email, display_key, display_name, display_note, format_checked_at,
    format_credits_grouped, format_credits_pair, format_full_datetime, idp_badge, key_status_badge,
    key_status_of, status_badge, subscription_badge, usage_color,
};
use crate::ui::icons::{draw_icon, Icon};
use crate::ui::modals::key_modals::region_label;
use crate::ui::theme::{TagColor, ThemePalette};
use crate::ui::views::accounts::{
    account_display_email, account_display_note, privacy_enabled_for, request_filter_reset,
    AccountLoginDrawerState,
};
use crate::ui::views::context::{AppRoute, UiAction, UiShared};
use crate::ui::widgets::{
    ant_button, ant_percent_text, ant_segmented_bar, ant_tag, ant_tag_borderless, ant_tag_width,
    hover_shadow, section_card, strong, BtnKind, BtnSize,
};
use crate::utils::now_ms;
use chrono::Timelike;
use egui::{
    pos2, vec2, Align, Color32, CornerRadius, Frame, Layout, Margin, Mesh, RichText, Sense,
    Shadow, Shape, Stroke, Vec2,
};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

static APP_LOGO_PNG: &[u8] = include_bytes!("../../../resources/icons/kiro-logo.png");

struct DetectOutcome {
    manual: bool,
    ide_refresh: Option<String>,
    cli_active: Option<KiroCliActive>,
}

#[derive(Default)]
struct QuotaAggregate {
    valid_count: usize,
    total_limit: f64,
    total_used: f64,
    available: f64,
    excess: f64,
    percent_used: f64,
    over_quota_count: usize,
}

#[derive(Default)]
pub struct HomeViewState {
    initialized: bool,
    detecting: bool,
    cli_external: Option<KiroCliActive>,
    detect_queue: Arc<Mutex<Option<DetectOutcome>>>,
    drawer: AccountLoginDrawerState,
    logo_tex: Option<egui::TextureHandle>,
    logo_loaded: bool,
}

impl HomeViewState {
    pub fn on_event(&mut self, event: &AppEvent) {
        if matches!(event, AppEvent::AccountsChanged) {
            // 账号变更后会在下帧从 Store 自动读取最新状态
        }
    }

    fn ensure_logo(&mut self, ctx: &egui::Context) {
        if self.logo_loaded {
            return;
        }
        self.logo_loaded = true;
        self.logo_tex = image::load_from_memory(APP_LOGO_PNG).ok().map(|img| {
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let ci = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            ctx.load_texture("home_kiro_logo", ci, egui::TextureOptions::LINEAR)
        });
    }

    pub(crate) fn is_detecting(&self) -> bool {
        self.detecting
    }

    pub(crate) fn trigger_detect(&mut self, manual: bool) {
        if self.detecting {
            return;
        }
        self.detecting = true;
        let queue = Arc::clone(&self.detect_queue);
        spawn(async move {
            let (ide_tok, cli_act) = tokio::join!(read_kiro_auth_token(), read_kiro_cli_active());
            let ide_refresh = ide_tok.map(|t| t.refresh_token).filter(|s| !s.is_empty());
            let cli_refresh = cli_act
                .as_ref()
                .and_then(|c| c.refresh_token.clone())
                .filter(|s| !s.is_empty());

            let mut store = get_account_data();
            let mut changed = false;
            let mut ide_matched_id: Option<String> = None;

            if let Some(ref rt) = ide_refresh {
                for acc in &mut store.accounts {
                    let hit = !is_account_trashed(acc) && acc.credentials.refresh_token == *rt;
                    if hit {
                        ide_matched_id = Some(acc.id.clone());
                    }
                    if acc.is_active != hit {
                        acc.is_active = hit;
                        changed = true;
                    }
                }
                if store.active_account_id != ide_matched_id {
                    store.active_account_id = ide_matched_id.clone();
                    changed = true;
                }
            } else {
                for acc in &mut store.accounts {
                    if acc.is_active {
                        acc.is_active = false;
                        changed = true;
                    }
                }
                if store.active_account_id.is_some() {
                    store.active_account_id = None;
                    changed = true;
                }
            }

            if let Some(ref rt) = cli_refresh {
                for acc in &mut store.accounts {
                    let hit = !is_account_trashed(acc) && acc.credentials.refresh_token == *rt;
                    if acc.is_active_cli != Some(hit) {
                        acc.is_active_cli = Some(hit);
                        changed = true;
                    }
                }
            } else {
                for acc in &mut store.accounts {
                    if acc.is_active_cli == Some(true) {
                        acc.is_active_cli = Some(false);
                        changed = true;
                    }
                }
            }

            if changed {
                set_account_data(store);
            }

            if let Ok(mut slot) = queue.lock() {
                *slot = Some(DetectOutcome {
                    manual,
                    ide_refresh,
                    cli_active: cli_act,
                });
            }
            crate::events::repaint();
        });
    }

    pub(crate) fn poll_detect(&mut self) {
        let outcome = self.detect_queue.lock().ok().and_then(|mut s| s.take());
        if let Some(out) = outcome {
            self.detecting = false;
            self.cli_external = out.cli_active;
            if out.manual {
                let ide_ok = out.ide_refresh.is_some();
                let cli_ok = self.cli_external.is_some();
                let signed_in = tr("app.detectSignedIn", "已登录");
                let signed_out = tr("app.detectSignedOut", "未登录");
                toast(
                    "success",
                    format!(
                        "IDE {}, CLI {}",
                        if ide_ok { &signed_in } else { &signed_out },
                        if cli_ok { &signed_in } else { &signed_out }
                    ),
                );
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        if !self.initialized {
            self.initialized = true;
            self.trigger_detect(false);
        }
        self.ensure_logo(ui.ctx());
        self.poll_detect();
        self.drawer.poll_async();

        let store = get_account_data_arc();
        let key_data = get_key_data();
        let settings = get_settings();
        let p = shared.palette;

        let active_accounts: Vec<&Account> = store
            .accounts
            .iter()
            .filter(|a| !is_account_trashed(a))
            .collect();
        let active_keys: Vec<&KeyEntry> = key_data
            .keys
            .iter()
            .filter(|k| !is_key_trashed(k))
            .collect();

        // 1. 欢迎横幅
        self.render_greeting_banner(ui, p);
        ui.add_space(14.0);

        // 2. 5 项凭据统计卡片
        let normal_acc = active_accounts
            .iter()
            .filter(|a| a.status == "active")
            .count();
        let abnormal_acc = active_accounts
            .iter()
            .filter(|a| matches!(a.status.as_str(), "error" | "banned"))
            .count();
        let normal_key = active_keys
            .iter()
            .filter(|k| key_status_of(k) == "normal")
            .count();
        let abnormal_key = active_keys
            .iter()
            .filter(|k| key_status_of(k) == "error")
            .count();

        let total_creds = active_accounts.len() + active_keys.len();
        let total_normal = normal_acc + normal_key;
        let total_abnormal = abnormal_acc + abnormal_key;

        let purple = Color32::from_rgb(0x72, 0x2e, 0xd1);
        let cyan = Color32::from_rgb(0x13, 0xc2, 0xc2);

        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            ui.columns(5, |cols| {
                render_stat_card(
                    &mut cols[0],
                    p,
                    "home_stat_total",
                    Icon::Shield,
                    purple,
                    &t("app.homeStatTotal"),
                    total_creds,
                    false,
                );

                if render_stat_card(
                    &mut cols[1],
                    p,
                    "home_stat_accounts",
                    Icon::Users,
                    p.info,
                    &t("app.homeStatAccounts"),
                    active_accounts.len(),
                    true,
                ) {
                    request_filter_reset();
                    shared.push(UiAction::Navigate(AppRoute::Accounts));
                }

                if render_stat_card(
                    &mut cols[2],
                    p,
                    "home_stat_keys",
                    Icon::Key,
                    cyan,
                    &t("app.homeStatKeys"),
                    active_keys.len(),
                    true,
                ) {
                    shared.push(UiAction::Navigate(AppRoute::Keys));
                }

                render_stat_card(
                    &mut cols[3],
                    p,
                    "home_stat_normal",
                    Icon::CheckCircleFilled,
                    p.success,
                    &t("app.statusNormal"),
                    total_normal,
                    false,
                );

                render_stat_card(
                    &mut cols[4],
                    p,
                    "home_stat_abnormal",
                    Icon::AlertTriangle,
                    p.danger,
                    &t("app.statusError"),
                    total_abnormal,
                    false,
                );
            });
        });

        // 3. 双栏额度统计（账户与 API Key 左右排列，两边都没有数据时整行不显示）
        let acc_quota = aggregate_account_quota(&active_accounts);
        let key_quota = aggregate_key_quota(&active_keys);
        if acc_quota.valid_count > 0 || key_quota.valid_count > 0 {
            let quota_min_h = if acc_quota.over_quota_count > 0 || key_quota.over_quota_count > 0
            {
                226.0
            } else {
                182.0
            };
            ui.add_space(14.0);
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                ui.columns(2, |cols| {
                    render_quota_stats_card(
                        &mut cols[0],
                        p,
                        &t("app.homeAccountQuota"),
                        Icon::Users,
                        p.info,
                        &t("app.quotaNounAccount"),
                        &acc_quota,
                        settings.usage_precision,
                        quota_min_h,
                    );
                    render_quota_stats_card(
                        &mut cols[1],
                        p,
                        &t("app.homeKeyQuota"),
                        Icon::Key,
                        cyan,
                        &t("app.quotaNounKey"),
                        &key_quota,
                        settings.usage_precision,
                        quota_min_h,
                    );
                });
            });
        }

        ui.add_space(14.0);

        // 4. 当前使用（外层分区卡片 + 内部三栏等高卡片）
        let ide_acc = active_accounts.iter().copied().find(|a| a.is_active);
        let cli_acc = active_accounts
            .iter()
            .copied()
            .find(|a| a.is_active_cli == Some(true));
        let gateway_key = if key_data.enabled {
            key_data
                .active_key_id
                .as_deref()
                .and_then(|id| active_keys.iter().copied().find(|k| k.id == id))
        } else {
            None
        };

        let acc_groups = store.groups.as_deref().unwrap_or(&[]);
        let key_groups = key_data.groups.as_deref().unwrap_or(&[]);

        section_card(ui, p, |ui| {
            // 卡片标题栏（左侧图标+标题，右侧重新检测按钮）
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                pastel_icon_box(ui, p, Icon::Zap, p.primary, 24.0, 14.0, 6);
                ui.label(strong(t("app.homeInUse"), 15.0).color(p.text_primary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let lbl = if self.detecting {
                        tr("app.detecting", "检测中…")
                    } else {
                        t("app.redetect")
                    };
                    let resp = ant_button(
                        ui,
                        p,
                        &lbl,
                        BtnKind::Default,
                        BtnSize::Small,
                        Some(Icon::Refresh),
                    );
                    if !self.detecting && resp.clicked() {
                        self.trigger_detect(true);
                    }
                });
            });

            draw_card_head_divider(ui, p);
            ui.add_space(8.0);

            let card_min_h = 166.0;
            ui.spacing_mut().item_spacing.x = 16.0;
            ui.columns(3, |cols| {
                // Card 1: Kiro IDE
                if let Some(acc) = ide_acc {
                    if render_active_account_card(
                        &mut cols[0],
                        p,
                        "home_active_ide",
                        "Kiro IDE",
                        acc,
                        acc_groups,
                        &settings,
                        card_min_h,
                    ) {
                        self.drawer.open_detail(acc.id.clone());
                    }
                } else if render_empty_active_card(
                    &mut cols[0],
                    p,
                    "Kiro IDE",
                    &t("app.homeIdeEmpty"),
                    &t("app.goAccounts"),
                    card_min_h,
                ) {
                    request_filter_reset();
                    shared.push(UiAction::Navigate(AppRoute::Accounts));
                }

                // Card 2: Kiro CLI · Crew
                if let Some(acc) = cli_acc {
                    if render_active_account_card(
                        &mut cols[1],
                        p,
                        "home_active_cli",
                        "Kiro CLI · Crew",
                        acc,
                        acc_groups,
                        &settings,
                        card_min_h,
                    ) {
                        self.drawer.open_detail(acc.id.clone());
                    }
                } else if let Some(ext) = &self.cli_external {
                    if render_external_cli_card(&mut cols[1], p, ext, card_min_h) {
                        request_filter_reset();
                        shared.push(UiAction::Navigate(AppRoute::Accounts));
                    }
                } else if render_empty_active_card(
                    &mut cols[1],
                    p,
                    "Kiro CLI · Crew",
                    &t("app.homeCliEmpty"),
                    &t("app.goAccounts"),
                    card_min_h,
                ) {
                    request_filter_reset();
                    shared.push(UiAction::Navigate(AppRoute::Accounts));
                }

                // Card 3: Kiro API Key（网关）
                if let Some(key) = gateway_key {
                    if render_active_key_card(
                        &mut cols[2],
                        p,
                        "home_active_key",
                        key,
                        key_groups,
                        &settings,
                        card_min_h,
                    ) {
                        shared.push(UiAction::Navigate(AppRoute::Keys));
                    }
                } else if render_empty_active_card(
                    &mut cols[2],
                    p,
                    &t("app.homeCardKeyTitle"),
                    &t("app.homeKeyEmpty"),
                    &t("app.goKeys"),
                    card_min_h,
                ) {
                    shared.push(UiAction::Navigate(AppRoute::Keys));
                }
            });
        });

        // 5. 账号详情抽屉 / 切号弹窗 / 工具检查
        self.drawer.show_overlays(ui.ctx(), shared, &settings, &store);
    }

    fn render_greeting_banner(&self, ui: &mut egui::Ui, p: &ThemePalette) {
        let hour = chrono::Local::now().hour();
        let greeting = if hour < 5 {
            t("app.greetNight")
        } else if hour < 9 {
            t("app.greetMorning")
        } else if hour < 12 {
            t("app.greetForenoon")
        } else if hour < 14 {
            t("app.greetNoon")
        } else if hour < 18 {
            t("app.greetAfternoon")
        } else {
            t("app.greetEvening")
        };

        let hero_id = ui.scope_id().with("hero_outer_rect");
        let hero_rect = ui
            .ctx()
            .data(|d| d.get_temp::<egui::Rect>(hero_id))
            .unwrap_or_else(|| {
                egui::Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 72.0))
            });

        let frame_resp = Frame::new()
            .fill(p.bg_card)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(12))
            .shadow(Shadow::NONE)
            .inner_margin(Margin::symmetric(24, 18))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let clipped = ui.painter().with_clip_rect(hero_rect);
                let right_a = Color32::from_rgba_unmultiplied(
                    p.primary.r(),
                    p.primary.g(),
                    p.primary.b(),
                    if p.is_dark { 38 } else { 28 },
                );
                let left_a = Color32::from_rgba_unmultiplied(
                    p.primary.r(),
                    p.primary.g(),
                    p.primary.b(),
                    if p.is_dark { 26 } else { 18 },
                );
                let zero_a = Color32::from_rgba_unmultiplied(p.primary.r(), p.primary.g(), p.primary.b(), 0);
                paint_radial_glow(
                    &clipped,
                    pos2(hero_rect.max.x - 40.0, hero_rect.center().y - 6.0),
                    115.0,
                    right_a,
                    zero_a,
                );
                paint_radial_glow(
                    &clipped,
                    pos2(hero_rect.min.x + 50.0, hero_rect.max.y - 6.0),
                    88.0,
                    left_a,
                    zero_a,
                );

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 16.0;
                    if let Some(ref tex) = self.logo_tex {
                        ui.add(
                            egui::Image::new(tex)
                                .fit_to_exact_size(Vec2::splat(48.0))
                                .corner_radius(CornerRadius::same(12)),
                        );
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        ui.label(
                            strong(
                                t_fmt("app.homeWelcome", &[("greeting", &greeting)]),
                                20.0,
                            )
                            .color(p.primary),
                        );
                        ui.label(
                            RichText::new(t("app.appTagline"))
                                .size(13.0)
                                .color(p.text_muted),
                        );
                    });
                });
            });
        let outer_rect = frame_resp.response.rect.shrink(1.0);
        ui.ctx().data_mut(|d| d.insert_temp(hero_id, outer_rect));
    }
}

fn paint_radial_glow(
    painter: &egui::Painter,
    center: egui::Pos2,
    radius: f32,
    inner: Color32,
    outer: Color32,
) {
    const SEGMENTS: usize = 28;
    let mut mesh = Mesh::default();
    mesh.colored_vertex(center, inner);
    for i in 0..=SEGMENTS {
        let a = (i as f32 / SEGMENTS as f32) * std::f32::consts::TAU;
        mesh.colored_vertex(pos2(center.x + a.cos() * radius, center.y + a.sin() * radius), outer);
    }
    for i in 1..=SEGMENTS {
        mesh.add_triangle(0, i as u32, (i + 1) as u32);
    }
    painter.add(Shape::mesh(mesh));
}

fn pastel_icon_box(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    icon: Icon,
    accent: Color32,
    box_sz: f32,
    icon_sz: f32,
    radius: u8,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(box_sz), Sense::hover());
    if ui.is_rect_visible(rect) {
        let bg = mix_rgb(p.bg_card, accent, if p.is_dark { 0.18 } else { 0.10 });
        ui.painter()
            .rect_filled(rect, CornerRadius::same(radius), bg);
        let ir = egui::Rect::from_center_size(rect.center(), Vec2::splat(icon_sz));
        crate::ui::icons::paint_icon(ui.painter(), ir, icon, accent);
    }
}

fn draw_card_head_divider(ui: &mut egui::Ui, p: &ThemePalette) {
    ui.add_space(6.0);
    let rect = ui.available_rect_before_wrap();
    let y = rect.min.y;
    ui.painter().line_segment(
        [pos2(rect.min.x - 16.0, y), pos2(rect.max.x + 16.0, y)],
        Stroke::new(1.0, p.border_secondary),
    );
}

#[allow(clippy::too_many_arguments)]
fn render_stat_card(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    id_salt: &str,
    icon: Icon,
    icon_color: Color32,
    label: &str,
    value: usize,
    clickable: bool,
) -> bool {
    let id = ui.make_persistent_id(id_salt);
    let hovered = clickable && ui.ctx().read_response(id).is_some_and(|r| r.hovered());
    let (fill, stroke, shadow) = if hovered {
        (
            mix_rgb(p.bg_card, p.primary, 0.08),
            Stroke::new(1.0, mix_rgb(p.border, p.primary, 0.32)),
            hover_shadow(p),
        )
    } else {
        (p.bg_card, Stroke::new(1.0, p.border), Shadow::NONE)
    };

    let inner = Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(12))
        .shadow(shadow)
        .inner_margin(Margin::symmetric(16, 14))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                pastel_icon_box(ui, p, icon, icon_color, 38.0, 18.0, 10);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.label(RichText::new(label).size(13.5).color(p.text_muted));
                    ui.label(strong(value.to_string(), 20.0).color(p.text_primary));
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

fn mix_rgb(base: Color32, tint: Color32, t: f32) -> Color32 {
    let k = t.clamp(0.0, 1.0);
    let mix = |a: u8, b: u8| -> u8 {
        ((a as f32) * (1.0 - k) + (b as f32) * k)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(
        mix(base.r(), tint.r()),
        mix(base.g(), tint.g()),
        mix(base.b(), tint.b()),
    )
}

fn aggregate_account_quota(accounts: &[&Account]) -> QuotaAggregate {
    let mut agg = QuotaAggregate::default();
    let mut effective_used = 0.0;
    for acc in accounts {
        if acc.status != "active" || acc.usage.limit <= 0.0 {
            continue;
        }
        let limit = acc.usage.limit;
        let used = acc.usage.current;
        agg.valid_count += 1;
        agg.total_limit += limit;
        agg.total_used += used;
        effective_used += used.min(limit);
        agg.available += (limit - used).max(0.0);
        if used > limit {
            agg.over_quota_count += 1;
        }
    }
    agg.excess = agg.total_used - effective_used;
    agg.percent_used = if agg.total_limit > 0.0 {
        (effective_used / agg.total_limit) * 100.0
    } else {
        0.0
    };
    agg
}

fn aggregate_key_quota(keys: &[&KeyEntry]) -> QuotaAggregate {
    let mut agg = QuotaAggregate::default();
    let mut effective_used = 0.0;
    for key in keys {
        if key_status_of(key) == "error" {
            continue;
        }
        let limit = key.total_credits.unwrap_or(0.0);
        if limit <= 0.0 {
            continue;
        }
        let used = key.used_credits.unwrap_or(0.0);
        agg.valid_count += 1;
        agg.total_limit += limit;
        agg.total_used += used;
        effective_used += used.min(limit);
        agg.available += (limit - used).max(0.0);
        if used > limit {
            agg.over_quota_count += 1;
        }
    }
    agg.excess = agg.total_used - effective_used;
    agg.percent_used = if agg.total_limit > 0.0 {
        (effective_used / agg.total_limit) * 100.0
    } else {
        0.0
    };
    agg
}

fn render_quota_progress_bar(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    percent_0_to_100: f64,
    fill_color: Color32,
    height: f32,
) {
    let pct = (percent_0_to_100 / 100.0).clamp(0.0, 1.0) as f32;
    let avail_w = ui.available_width().max(40.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, height), Sense::hover());
    let painter = ui.painter();
    let radius = CornerRadius::same((height * 0.5).ceil() as u8);
    painter.rect_filled(rect, radius, p.bar_off);
    if pct > 0.0 {
        let fill_w = (rect.width() * pct).max(height.min(rect.width()));
        let fill_rect = egui::Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
        painter.rect_filled(fill_rect, radius, fill_color);
    }
}

fn quota_bar_color(percent: f64) -> Color32 {
    if percent > 100.0 {
        Color32::from_rgb(0xf5, 0x22, 0x2d)
    } else if percent >= 80.0 {
        Color32::from_rgb(0xfa, 0x8c, 0x16)
    } else if percent >= 50.0 {
        Color32::from_rgb(0xfa, 0xdb, 0x14)
    } else {
        Color32::from_rgb(0x52, 0xc4, 0x1a)
    }
}

#[allow(clippy::too_many_arguments)]
fn render_quota_stats_card(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    title: &str,
    icon: Icon,
    icon_color: Color32,
    noun: &str,
    agg: &QuotaAggregate,
    precision: bool,
    min_h: f32,
) {
    section_card(ui, p, |ui| {
        ui.set_min_height(min_h);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            pastel_icon_box(ui, p, icon, icon_color, 26.0, 14.0, 8);
            ui.label(strong(title, 14.5).color(p.text_primary));
            ui.label(
                RichText::new(t_fmt(
                    "app.quotaBasedOn",
                    &[("count", &agg.valid_count.to_string()), ("noun", noun)],
                ))
                .size(12.0)
                .color(p.text_muted),
            );
        });
        draw_card_head_divider(ui, p);
        ui.add_space(10.0);

        if agg.valid_count == 0 {
            ui.add_space(48.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(t_fmt("app.quotaEmpty", &[("noun", noun)]))
                        .size(13.0)
                        .color(p.text_muted),
                );
            });
            return;
        }

        let no_quota_left = agg.valid_count > 0 && agg.available <= 0.0;
        let pct_text = if precision {
            format!("{:.2}", agg.percent_used)
        } else {
            format!("{:.1}", agg.percent_used)
        };
        let avail_col = if no_quota_left {
            p.danger
        } else {
            Color32::from_rgb(0x52, 0xc4, 0x1a)
        };

        let lbl_total = t("app.quotaTotal");
        let lbl_used = t("app.quotaUsed");
        let lbl_avail = t("app.quotaAvailable");
        let lbl_rate = t("app.quotaUsageRate");
        let tiles = [
            (
                Icon::TrendUp,
                Color32::from_rgb(0x16, 0x77, 0xff),
                lbl_total.as_str(),
                format_credits_grouped(Some(agg.total_limit), false),
                p.text_primary,
            ),
            (
                Icon::Activity,
                Color32::from_rgb(0xfa, 0x8c, 0x16),
                lbl_used.as_str(),
                format_credits_grouped(Some(agg.total_used), precision),
                p.text_primary,
            ),
            (
                Icon::Zap,
                Color32::from_rgb(0x52, 0xc4, 0x1a),
                lbl_avail.as_str(),
                format_credits_grouped(Some(agg.available), precision),
                avail_col,
            ),
            (
                Icon::BarChart,
                Color32::from_rgb(0x72, 0x2e, 0xd1),
                lbl_rate.as_str(),
                format!("{pct_text}%"),
                p.text_primary,
            ),
        ];

        if ui.available_width() >= 715.0 {
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.columns(4, |cols| {
                    for (idx, (ic, ic_col, lbl, val, val_col)) in tiles.iter().enumerate() {
                        quota_tile(&mut cols[idx], p, *ic, *ic_col, lbl, val, *val_col);
                    }
                });
            });
        } else {
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.columns(2, |cols| {
                    quota_tile(
                        &mut cols[0],
                        p,
                        tiles[0].0,
                        tiles[0].1,
                        tiles[0].2,
                        &tiles[0].3,
                        tiles[0].4,
                    );
                    quota_tile(
                        &mut cols[1],
                        p,
                        tiles[1].0,
                        tiles[1].1,
                        tiles[1].2,
                        &tiles[1].3,
                        tiles[1].4,
                    );
                });
            });
            ui.add_space(10.0);
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.columns(2, |cols| {
                    quota_tile(
                        &mut cols[0],
                        p,
                        tiles[2].0,
                        tiles[2].1,
                        tiles[2].2,
                        &tiles[2].3,
                        tiles[2].4,
                    );
                    quota_tile(
                        &mut cols[1],
                        p,
                        tiles[3].0,
                        tiles[3].1,
                        tiles[3].2,
                        &tiles[3].3,
                        tiles[3].4,
                    );
                });
            });
        }

        ui.add_space(10.0);
        let bar_col = quota_bar_color(agg.percent_used);
        let (pill_bg, pill_fg) = if !p.is_dark && agg.percent_used >= 50.0 && agg.percent_used < 80.0 {
            (
                Color32::from_rgb(0xfe, 0xf9, 0xdb),
                Color32::from_rgb(0xd4, 0x88, 0x06),
            )
        } else {
            (
                mix_rgb(p.bg_card, bar_col, if p.is_dark { 0.18 } else { 0.15 }),
                bar_col,
            )
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().interact_size.y = 20.0;
            ui.label(RichText::new(t("app.quotaProgress")).size(12.0).color(p.text_muted));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                // 使用率胶囊 pill
                Frame::new()
                    .fill(pill_bg)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(8, 2))
                    .show(ui, |ui| {
                        ui.label(strong(format!("{pct_text}%"), 12.0).color(pill_fg));
                    });
                ui.label(
                    RichText::new(format!(
                        "{} / {}",
                        format_credits_grouped(Some(agg.total_used), precision),
                        format_credits_grouped(Some(agg.total_limit), false)
                    ))
                    .size(12.0)
                    .color(p.text_muted),
                );
            });
        });
        ui.add_space(4.0);
        render_quota_progress_bar(ui, p, agg.percent_used, bar_col, 10.0);

        if agg.over_quota_count > 0 {
            ui.add_space(8.0);
            let (bg, border, _) = p.tag(TagColor::Warning);
            Frame::new()
                .fill(bg)
                .stroke(Stroke::new(1.0, border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().interact_size.y = 18.0;
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                        crate::ui::icons::paint_icon(
                            ui.painter(),
                            ir,
                            Icon::ExclamationCircleFilled,
                            p.warning,
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(t_fmt(
                                    "app.quotaOverWarning",
                                    &[
                                        ("count", &agg.over_quota_count.to_string()),
                                        ("noun", noun),
                                        ("excess", &format_credits_grouped(Some(agg.excess), precision)),
                                    ],
                                ))
                                .size(12.0)
                                .color(p.text_primary),
                            )
                            .wrap(),
                        );
                    });
                });
        }
    });
}

fn quota_tile(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    icon: Icon,
    icon_color: Color32,
    label: &str,
    value: &str,
    value_color: Color32,
) {
    Frame::new()
        .fill(p.bg_code)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().interact_size.y = 16.0;
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                draw_icon(ui, icon, 12.0, icon_color);
                ui.label(RichText::new(label).size(12.0).color(p.text_muted));
            });
            ui.add(
                egui::Label::new(strong(value, 18.0).color(value_color)).truncate(),
            );
        });
}

fn color_to_tag(color: Color32) -> TagColor {
    if color == Color32::from_rgb(0x52, 0xc4, 0x1a) {
        TagColor::Success
    } else if color == Color32::from_rgb(0xfa, 0x8c, 0x16) {
        TagColor::Orange
    } else if color == Color32::from_rgb(0xfa, 0xad, 0x14) {
        TagColor::Warning
    } else if color == Color32::from_rgb(0xff, 0x4d, 0x4f)
        || color == Color32::from_rgb(0xf5, 0x22, 0x2d)
    {
        TagColor::Error
    } else if color == Color32::from_rgb(0x16, 0x77, 0xff)
        || color == Color32::from_rgb(0x2f, 0x54, 0xeb)
    {
        TagColor::Processing
    } else if color == Color32::from_rgb(0x72, 0x2e, 0xd1)
        || color == Color32::from_rgb(0xeb, 0x2f, 0x96)
    {
        TagColor::Purple
    } else if color == Color32::from_rgb(0x13, 0xc2, 0xc2) {
        TagColor::Cyan
    } else {
        TagColor::Default
    }
}

fn item_group_names(
    group_id: Option<&str>,
    group_ids: Option<&[String]>,
    all_groups: &[AccountGroup],
) -> Vec<String> {
    let mut ids = HashSet::new();
    if let Some(id) = group_id.filter(|s| !s.is_empty()) {
        ids.insert(id);
    }
    if let Some(list) = group_ids {
        for id in list {
            if !id.is_empty() {
                ids.insert(id.as_str());
            }
        }
    }
    all_groups
        .iter()
        .filter(|g| ids.contains(g.id.as_str()))
        .map(|g| g.name.clone())
        .collect()
}

fn token_foot_text(expires_at: i64) -> (String, bool) {
    if expires_at <= 0 {
        return (t("app.tokenUnknown"), true);
    }
    let rem = expires_at - now_ms();
    if rem <= 0 {
        return (t("app.tokenExpired"), true);
    }
    let mins = (rem as f64 / 60_000.0).round() as i64;
    if mins <= 0 {
        return (t("app.tokenExpired"), true);
    }
    if mins < 60 {
        return (t_fmt("app.tokenMinutes", &[("count", &mins.to_string())]), mins < 10);
    }
    (
        t_fmt("app.tokenHours", &[("count", &(mins / 60).to_string())]),
        false,
    )
}

fn format_percent_home(ratio_0_to_1: f64) -> String {
    let v = (ratio_0_to_1 * 100.0).clamp(0.0, 100.0);
    if v <= 0.0 {
        "0".to_string()
    } else if v >= 100.0 {
        "100".to_string()
    } else {
        format!("{v:.2}")
    }
}

#[allow(clippy::too_many_arguments)]
fn render_active_account_card(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    id_salt: &str,
    card_title: &str,
    acc: &Account,
    groups: &[AccountGroup],
    settings: &AppSettings,
    min_h: f32,
) -> bool {
    let border_col = if card_title == "Kiro IDE" {
        Color32::from_rgb(0x52, 0xc4, 0x1a)
    } else {
        Color32::from_rgb(0x16, 0x77, 0xff)
    };
    let id = ui.make_persistent_id(id_salt);
    let hovered = ui.ctx().read_response(id).is_some_and(|r| r.hovered());

    let primary_text = account_display_email(acc, settings);
    let secondary_text = display_name(acc, privacy_enabled_for(settings, "nickname"));
    let note_raw = account_display_note(acc, settings);
    let note_text = t_fmt(
        "app.homeCardNote",
        &[("note", if note_raw.is_empty() { "-" } else { &note_raw })],
    );

    let (st_text, st_col) = status_badge(&acc.status);
    let (sub_text, sub_col) =
        subscription_badge(&acc.subscription.sub_type, acc.subscription.title.as_deref());
    let (idp_text, idp_col) = idp_badge(&acc.idp);
    let mask_group = privacy_enabled_for(settings, "group");
    let group_names = item_group_names(acc.group_id.as_deref(), acc.group_ids.as_deref(), groups);

    let ratio = acc.usage.percent_used.clamp(0.0, 1.0);
    let pct_str = format_percent_home(ratio);
    let bar_col = usage_color(ratio);
    let (foot_text, foot_warn) = token_foot_text(acc.credentials.expires_at);
    let foot_extra = acc
        .subscription
        .days_remaining
        .map(|d| t_fmt("app.subscriptionDaysLeft", &[("days", &d.to_string())]));
    let cli_tag_lbl = t("app.cliInUse");
    let ide_tag_lbl = t("app.ideInUse");

    let inner = Frame::new()
        .fill(p.bg_card)
        .stroke(Stroke::new(1.0, border_col))
        .corner_radius(CornerRadius::same(14))
        .shadow(if hovered {
            hover_shadow(p)
        } else {
            Shadow::NONE
        })
        .inner_margin(Margin {
            left: 16,
            right: 16,
            top: 14,
            bottom: 10,
        })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(min_h);
            ui.spacing_mut().item_spacing.y = 7.0;
            ui.spacing_mut().interact_size.y = 18.0;

            // 头部：左身份信息 + 右上角使用中/状态标签（使用 20px ant_tag_width 精确计算）
            let mut tags_w = ant_tag_width(ui, st_text, false);
            if acc.is_active_cli == Some(true) {
                tags_w += ant_tag_width(ui, &cli_tag_lbl, false) + 4.0;
            }
            if acc.is_active {
                tags_w += ant_tag_width(ui, &ide_tag_lbl, false) + 4.0;
            }
            let id_w = (ui.available_width() - tags_w - 10.0).max(52.0);

            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(id_w, 0.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.set_max_width(id_w);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        let primary_col = if hovered { p.primary } else { p.text_primary };
                        ui.add(
                            egui::Label::new(strong(&primary_text, 13.5).color(primary_col))
                                .truncate(),
                        );
                        if !secondary_text.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&secondary_text)
                                        .size(12.0)
                                        .color(p.text_muted),
                                )
                                .truncate(),
                            );
                        }
                        ui.add(
                            egui::Label::new(
                                RichText::new(&note_text).size(12.0).color(p.text_muted),
                            )
                            .truncate(),
                        );
                    },
                );

                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let _ = ant_tag(ui, p, st_text, color_to_tag(st_col));
                    if acc.is_active_cli == Some(true) {
                        let _ = ant_tag(ui, p, &cli_tag_lbl, TagColor::Processing);
                    }
                    if acc.is_active {
                        let _ = ant_tag(ui, p, &ide_tag_lbl, TagColor::Success);
                    }
                });
            });

            // 标签行：订阅、登录方式、分组（无边框 Ant Tag）
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                let _ = ant_tag_borderless(ui, p, &sub_text, color_to_tag(sub_col));
                let _ = ant_tag_borderless(ui, p, idp_text, color_to_tag(idp_col));
                for g in &group_names {
                    let lbl = if mask_group { "***" } else { g.as_str() };
                    let _ = ant_tag_borderless(ui, p, lbl, TagColor::Purple);
                }
            });

            // 用量块
            Frame::new()
                .fill(p.bg_block)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let bar_w = (ui.available_width() - 62.0).max(60.0);
                        ui.allocate_ui(vec2(bar_w, 13.0), |ui| {
                            ant_segmented_bar(ui, p, ratio, 13.0, bar_col);
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ant_percent_text(ui, &pct_str, 16.0, 11.5, bar_col);
                        });
                    });
                    ui.horizontal(|ui| {
                        ui.label(
                            strong(
                                format_credits_pair(
                                    Some(acc.usage.current),
                                    Some(acc.usage.limit),
                                    settings.usage_precision,
                                    false,
                                ),
                                12.5,
                            )
                            .color(p.text_primary),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            ui.label(
                                RichText::new(format_checked_at(acc.last_checked_at))
                                    .size(11.5)
                                    .color(p.text_muted),
                            )
                            .on_hover_text(t_fmt(
                                "app.usageUpdatedAt",
                                &[("time", &format_full_datetime(acc.last_checked_at))],
                            ));
                            draw_icon(ui, Icon::Clock, 11.5, p.text_muted);
                        });
                    });
                });

            if let Some(err) = acc.last_error.as_deref().filter(|s| !s.trim().is_empty()) {
                Frame::new()
                    .fill(p.tag(TagColor::Error).0)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(err).size(11.5).color(p.danger),
                            )
                            .truncate(),
                        )
                        .on_hover_text(err);
                    });
            }

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let foot_col = if foot_warn { p.warning } else { p.text_muted };
                draw_icon(ui, Icon::Clock, 11.5, foot_col);
                ui.label(RichText::new(foot_text).size(11.5).color(foot_col));
                if let Some(extra) = foot_extra {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(extra).size(11.5).color(p.text_muted));
                    });
                }
            });
        });

    let resp = ui
        .interact(inner.response.rect, id, Sense::click())
        .on_hover_text(t_fmt("app.homeCardViewDetail", &[("name", card_title)]));
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

fn render_external_cli_card(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    cli: &KiroCliActive,
    min_h: f32,
) -> bool {
    let id = ui.make_persistent_id("home_active_cli_ext");
    let hovered = ui.ctx().read_response(id).is_some_and(|r| r.hovered());
    let inner = Frame::new()
        .fill(p.bg_card)
        .stroke(Stroke::new(1.0, p.info))
        .corner_radius(CornerRadius::same(10))
        .shadow(if hovered {
            hover_shadow(p)
        } else {
            Shadow::NONE
        })
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(min_h - 16.0);
            ui.horizontal(|ui| {
                ui.label(strong("Kiro CLI · Crew", 13.5).color(p.info));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let _ = ant_tag(ui, p, "本机已登录", TagColor::Processing);
                });
            });
            ui.add_space(8.0);
            let email = cli.email.as_deref().unwrap_or("未绑定到账本的 CLI 会话");
            ui.label(strong(email, 14.0).color(p.text_primary));
            if let Some(at) = &cli.account_type {
                ui.label(RichText::new(format!("类型: {at}")).size(12.0).color(p.text_muted));
            }
            ui.add_space(10.0);
            ui.label(
                RichText::new("该 CLI 登录会话不在当前账号列表中，点击前往账户管理同步或切换")
                    .size(12.0)
                    .color(p.text_muted),
            );
        });
    let resp = ui.interact(inner.response.rect, id, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

#[allow(clippy::too_many_arguments)]
fn render_active_key_card(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    id_salt: &str,
    key: &KeyEntry,
    groups: &[AccountGroup],
    settings: &AppSettings,
    min_h: f32,
) -> bool {
    let border_col = Color32::from_rgb(0x72, 0x2e, 0xd1);
    let id = ui.make_persistent_id(id_salt);
    let hovered = ui.ctx().read_response(id).is_some_and(|r| r.hovered());

    let mask_key =
        settings.privacy_mode && settings.key_privacy_fields.iter().any(|f| f == "apiKey");
    let mask_email =
        settings.privacy_mode && settings.key_privacy_fields.iter().any(|f| f == "email");
    let mask_note =
        settings.privacy_mode && settings.key_privacy_fields.iter().any(|f| f == "note");
    let mask_group =
        settings.privacy_mode && settings.key_privacy_fields.iter().any(|f| f == "group");

    let primary_text = display_key(&key.key, mask_key);
    let secondary_text = key
        .email
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|e| display_email(e, mask_email));
    let note_raw = display_note(key.note.as_deref(), mask_note);
    let note_text = t_fmt(
        "app.homeCardNote",
        &[("note", if note_raw.is_empty() { "-" } else { &note_raw })],
    );

    let (st_text, st_col) = key_status_badge(key);
    let tier_raw = key.tier.as_deref().or(key.subscription.as_deref()).unwrap_or("Free");
    let (_, tier_col) = subscription_badge(tier_raw, None);
    let tier_unknown = t("app.tierUnknown");
    let tier_label = key
        .subscription
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&tier_unknown);
    let reg_label = region_label(&key.region);
    let group_names = item_group_names(key.group_id.as_deref(), key.group_ids.as_deref(), groups);

    let total = key.total_credits.unwrap_or(0.0);
    let used = key.used_credits.unwrap_or(0.0);
    let ratio = if total > 0.0 {
        (used / total).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let pct_str = format_percent_home(ratio);
    let bar_col = usage_color(ratio);

    let updated_text = if key.last_checked_at.is_some() {
        format_checked_at(key.last_checked_at)
    } else {
        t("app.notSynced")
    };

    let foot_text = if let Some(reset_at) = key.next_reset_at {
        let days = ((reset_at - now_ms()) as f64 / 86_400_000.0).ceil().max(0.0) as i64;
        t_fmt("app.quotaResetInDays", &[("days", &days.to_string())])
    } else {
        t("app.quotaResetUnknown")
    };
    let gw_tag_lbl = t("app.gatewayInUse");

    let err_opt = key
        .last_error
        .as_deref()
        .or(key.last_chat_error.as_deref())
        .filter(|s| !s.trim().is_empty());

    let inner = Frame::new()
        .fill(p.bg_card)
        .stroke(Stroke::new(1.0, border_col))
        .corner_radius(CornerRadius::same(14))
        .shadow(if hovered {
            hover_shadow(p)
        } else {
            Shadow::NONE
        })
        .inner_margin(Margin {
            left: 16,
            right: 16,
            top: 14,
            bottom: 10,
        })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(min_h);
            ui.spacing_mut().item_spacing.y = 7.0;
            ui.spacing_mut().interact_size.y = 18.0;

            let tags_w = ant_tag_width(ui, st_text, false)
                + ant_tag_width(ui, &gw_tag_lbl, false)
                + 14.0;
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_max_width((ui.available_width() - tags_w).max(80.0));
                    ui.spacing_mut().item_spacing.y = 2.0;
                    let primary_col = if hovered { p.primary } else { p.text_primary };
                    ui.add(
                        egui::Label::new(strong(&primary_text, 13.5).color(primary_col)).truncate(),
                    );
                    if let Some(ref sec) = secondary_text {
                        ui.add(
                            egui::Label::new(
                                RichText::new(sec).size(12.0).color(p.text_muted),
                            )
                            .truncate(),
                        );
                    }
                    ui.add(
                        egui::Label::new(RichText::new(&note_text).size(12.0).color(p.text_muted))
                            .truncate(),
                    );
                });

                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let _ = ant_tag(ui, p, st_text, color_to_tag(st_col));
                    let _ = ant_tag(ui, p, &gw_tag_lbl, TagColor::Purple);
                });
            });

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                let _ = ant_tag_borderless(ui, p, tier_label, color_to_tag(tier_col));
                let _ = ant_tag_borderless(ui, p, &reg_label, TagColor::Default);
                for g in &group_names {
                    let lbl = if mask_group { "***" } else { g.as_str() };
                    let _ = ant_tag_borderless(ui, p, lbl, TagColor::Purple);
                }
            });

            Frame::new()
                .fill(p.bg_block)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let bar_w = (ui.available_width() - 62.0).max(60.0);
                        ui.allocate_ui(vec2(bar_w, 13.0), |ui| {
                            ant_segmented_bar(ui, p, ratio, 13.0, bar_col);
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ant_percent_text(ui, &pct_str, 16.0, 11.5, bar_col);
                        });
                    });
                    ui.horizontal(|ui| {
                        ui.label(
                            strong(
                                format_credits_pair(
                                    key.used_credits,
                                    key.total_credits,
                                    settings.usage_precision,
                                    false,
                                ),
                                12.5,
                            )
                            .color(p.text_primary),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            ui.label(
                                RichText::new(&updated_text).size(11.5).color(p.text_muted),
                            );
                            draw_icon(ui, Icon::Clock, 11.5, p.text_muted);
                        });
                    });
                });

            if let Some(err) = err_opt {
                Frame::new()
                    .fill(p.tag(TagColor::Error).0)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(err).size(11.5).color(p.danger),
                            )
                            .truncate(),
                        )
                        .on_hover_text(err);
                    });
            }

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                draw_icon(ui, Icon::Clock, 11.5, p.text_muted);
                ui.label(RichText::new(foot_text).size(11.5).color(p.text_muted));
            });
        });

    let resp = ui
        .interact(inner.response.rect, id, Sense::click())
        .on_hover_text(t_fmt(
            "app.homeCardViewDetail",
            &[("name", &t("app.homeCardKeyTitle"))],
        ));
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

fn render_empty_active_card(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    title: &str,
    empty_desc: &str,
    action_label: &str,
    min_h: f32,
) -> bool {
    let mut clicked = false;
    Frame::new()
        .fill(p.bg_card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(14))
        .shadow(Shadow::NONE)
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(min_h);
            ui.label(strong(title, 12.0).color(p.text_muted));
            ui.add_space(16.0);
            ui.vertical_centered(|ui| {
                // Ant Design Simple Empty Box 矢量图标
                let (box_r, _) = ui.allocate_exact_size(vec2(48.0, 32.0), Sense::hover());
                if ui.is_rect_visible(box_r) {
                    let pt = ui.painter();
                    let stroke = Stroke::new(1.1, p.border_control);
                    let fill_box = p.bg_block;
                    let body = egui::Rect::from_min_max(
                        pos2(box_r.min.x + 8.0, box_r.min.y + 11.0),
                        pos2(box_r.max.x - 8.0, box_r.max.y - 2.0),
                    );
                    pt.rect(
                        body,
                        CornerRadius::same(4),
                        fill_box,
                        stroke,
                        egui::StrokeKind::Inside,
                    );
                    let trap = vec![
                        pos2(box_r.min.x + 12.0, box_r.min.y + 3.0),
                        pos2(box_r.max.x - 12.0, box_r.min.y + 3.0),
                        pos2(box_r.max.x - 8.0, box_r.min.y + 11.0),
                        pos2(box_r.min.x + 8.0, box_r.min.y + 11.0),
                    ];
                    pt.add(Shape::convex_polygon(trap, p.bg_card, stroke));
                    pt.line_segment(
                        [
                            pos2(box_r.center().x - 7.0, body.center().y),
                            pos2(box_r.center().x + 7.0, body.center().y),
                        ],
                        stroke,
                    );
                }
                ui.add_space(8.0);
                ui.label(RichText::new(empty_desc).size(12.5).color(p.text_muted));
                ui.add_space(10.0);
                if ant_button(ui, p, action_label, BtnKind::Primary, BtnSize::Small, None).clicked()
                {
                    clicked = true;
                }
            });
        });
    clicked
}
