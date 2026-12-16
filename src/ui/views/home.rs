// 主页视图：问候横幅、5 项总览卡片、双栏额度统计、3 端当前使用卡片（IDE / CLI / API Key 网关）
use crate::events::{toast, AppEvent};
use crate::kiro::auth::read_kiro_auth_token;
use crate::kiro::cli_auth::read_kiro_cli_active;
use crate::runtime::spawn;
use crate::store::{
    get_account_data, get_account_data_arc, get_key_data, get_settings, set_account_data,
};
use crate::types::{
    is_account_trashed, is_key_trashed, Account, AppSettings, KeyEntry, KiroCliActive,
};
use crate::ui::helpers::{
    display_key, format_checked_at, format_countdown, format_credits, format_credits_pair,
    idp_badge, key_status_badge, key_status_of, status_badge, subscription_badge, token_life_label,
    usage_color,
};
use crate::ui::icons::{draw_icon, icon_badge, Icon};
use crate::ui::theme::ThemePalette;
use crate::ui::views::accounts::{
    account_display_email, account_display_title, render_segmented_bar, request_filter_reset,
    AccountLoginDrawerState,
};
use crate::ui::views::context::{AppRoute, UiAction, UiShared};
use crate::ui::widgets::{
    badge_pill, card_shadow, quota_bar, section_card, section_header, stat_tile_clickable,
    status_dot_pill,
};
use chrono::Timelike;
use egui::{pos2, vec2, Align, Color32, CornerRadius, Frame, Layout, Margin, Rect, RichText, Stroke};
use std::sync::{Arc, Mutex};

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
    has_over: bool,
}

impl QuotaAggregate {
    fn available(&self) -> f64 {
        (self.total_limit - self.total_used).max(0.0)
    }

    fn percent(&self) -> f64 {
        if self.total_limit > 0.0 {
            (self.total_used / self.total_limit * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        }
    }
}

#[derive(Default)]
pub struct HomeViewState {
    initialized: bool,
    detecting: bool,
    cli_external: Option<KiroCliActive>,
    detect_queue: Arc<Mutex<Option<DetectOutcome>>>,
    drawer: AccountLoginDrawerState,
}

impl HomeViewState {
    pub fn on_event(&mut self, event: &AppEvent) {
        if matches!(event, AppEvent::AccountsChanged) {
            // 账号变更后会在下帧从 Store 自动读取最新状态
        }
    }

    fn trigger_detect(&mut self, manual: bool) {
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

    fn poll_detect(&mut self) {
        let outcome = self.detect_queue.lock().ok().and_then(|mut s| s.take());
        if let Some(out) = outcome {
            self.detecting = false;
            self.cli_external = out.cli_active;
            if out.manual {
                let ide_ok = out.ide_refresh.is_some();
                let cli_ok = self.cli_external.is_some();
                toast(
                    "success",
                    format!(
                        "检测完成：IDE {}，CLI {}",
                        if ide_ok { "已登录" } else { "未登录" },
                        if cli_ok { "已登录" } else { "未登录" }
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

        // 1. 问候横幅
        self.render_greeting_banner(ui, p, active_accounts.len(), active_keys.len());
        ui.add_space(12.0);

        // 2. 5 项统计卡片
        let normal_acc = active_accounts
            .iter()
            .filter(|a| a.status == "active")
            .count();
        let abnormal_acc = active_accounts
            .iter()
            .filter(|a| matches!(a.status.as_str(), "error" | "banned" | "expired"))
            .count();
        let normal_key = active_keys
            .iter()
            .filter(|k| key_status_of(k) == "active")
            .count();
        let abnormal_key = active_keys
            .iter()
            .filter(|k| key_status_of(k) == "error")
            .count();

        let total_creds = active_accounts.len() + active_keys.len();
        let total_normal = normal_acc + normal_key;
        let total_abnormal = abnormal_acc + abnormal_key;

        ui.columns(5, |cols| {
            stat_tile_clickable(
                &mut cols[0],
                p,
                Icon::Activity,
                "凭据总数",
                &total_creds.to_string(),
                "账号 + API Key",
                p.primary,
                false,
            );

            if stat_tile_clickable(
                &mut cols[1],
                p,
                Icon::Users,
                "账号数",
                &active_accounts.len().to_string(),
                "查看全部账号 →",
                p.info,
                true,
            ) {
                request_filter_reset();
                shared.push(UiAction::Navigate(AppRoute::Accounts));
            }

            if stat_tile_clickable(
                &mut cols[2],
                p,
                Icon::Key,
                "API Key 数",
                &active_keys.len().to_string(),
                "进入 Key 管理 →",
                p.primary,
                true,
            ) {
                shared.push(UiAction::Navigate(AppRoute::Keys));
            }

            stat_tile_clickable(
                &mut cols[3],
                p,
                Icon::Check,
                "正常",
                &total_normal.to_string(),
                &format!("账号 {normal_acc} · Key {normal_key}"),
                p.success,
                false,
            );
            stat_tile_clickable(
                &mut cols[4],
                p,
                Icon::AlertTriangle,
                "异常",
                &total_abnormal.to_string(),
                &format!("账号 {abnormal_acc} · Key {abnormal_key}"),
                if total_abnormal > 0 { p.danger } else { p.text_muted },
                false,
            );
        });

        // 3. 双栏额度统计（账户 & API Key）
        let acc_quota = aggregate_account_quota(&active_accounts);
        let key_quota = aggregate_key_quota(&active_keys);
        if acc_quota.valid_count > 0 || key_quota.valid_count > 0 {
            ui.add_space(12.0);
            ui.columns(2, |cols| {
                render_quota_stats_card(
                    &mut cols[0],
                    p,
                    "账户额度统计",
                    &acc_quota,
                    settings.usage_precision,
                );
                render_quota_stats_card(
                    &mut cols[1],
                    p,
                    "API Key 额度统计",
                    &key_quota,
                    settings.usage_precision,
                );
            });
        }

        ui.add_space(14.0);

        // 4. 当前使用（IDE / CLI / API Key 网关）
        ui.horizontal(|ui| {
            draw_icon(ui, Icon::Zap, 16.0, p.primary);
            ui.label(
                RichText::new("当前使用")
                    .size(16.0)
                    .strong()
                    .color(p.text_primary),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let lbl = if self.detecting { "检测中…" } else { "重新检测" };
                if ui
                    .add_enabled(!self.detecting, egui::Button::new(lbl))
                    .clicked()
                {
                    self.trigger_detect(true);
                }
            });
        });
        ui.add_space(8.0);

        let ide_acc = active_accounts.iter().copied().find(|a| a.is_active);
        let cli_acc = active_accounts
            .iter()
            .copied()
            .find(|a| a.is_active_cli == Some(true));
        let active_key = key_data
            .active_key_id
            .as_deref()
            .and_then(|id| active_keys.iter().copied().find(|k| k.id == id));

        ui.columns(3, |cols| {
            // Card 1: Kiro IDE
            if let Some(acc) = ide_acc {
                let clicked = render_active_account_card(
                    &mut cols[0],
                    p,
                    "Kiro IDE",
                    acc,
                    &settings,
                );
                if clicked {
                    self.drawer.open_detail(acc.id.clone());
                }
            } else if render_empty_active_card(
                &mut cols[0],
                p,
                "Kiro IDE",
                "当前未检测到已激活的 Kiro IDE 账号",
                "前往账户管理切换 →",
            ) {
                request_filter_reset();
                shared.push(UiAction::Navigate(AppRoute::Accounts));
            }

            // Card 2: Kiro CLI · Crew
            if let Some(acc) = cli_acc {
                let clicked = render_active_account_card(
                    &mut cols[1],
                    p,
                    "Kiro CLI · Crew",
                    acc,
                    &settings,
                );
                if clicked {
                    self.drawer.open_detail(acc.id.clone());
                }
            } else if let Some(ext) = &self.cli_external {
                if render_external_cli_card(&mut cols[1], p, ext) {
                    request_filter_reset();
                    shared.push(UiAction::Navigate(AppRoute::Accounts));
                }
            } else if render_empty_active_card(
                &mut cols[1],
                p,
                "Kiro CLI · Crew",
                "当前未检测到本机 Kiro CLI 登录凭据",
                "前往账户管理登录 CLI →",
            ) {
                request_filter_reset();
                shared.push(UiAction::Navigate(AppRoute::Accounts));
            }

            // Card 3: Kiro API Key (网关)
            if let Some(key) = active_key {
                if render_active_key_card(
                    &mut cols[2],
                    p,
                    key,
                    key_data.enabled,
                    &settings,
                ) {
                    shared.push(UiAction::Navigate(AppRoute::Keys));
                }
            } else if render_empty_active_card(
                &mut cols[2],
                p,
                "Kiro API Key（网关）",
                "尚未绑定当前激活的网关 API Key",
                "前往 API Key 管理激活 →",
            ) {
                shared.push(UiAction::Navigate(AppRoute::Keys));
            }
        });

        // 5. 账号详情抽屉 / 切号弹窗 / 工具检查
        self.drawer.show_overlays(ui.ctx(), shared, &settings, &store);
    }

    fn render_greeting_banner(
        &self,
        ui: &mut egui::Ui,
        p: &ThemePalette,
        acc_count: usize,
        key_count: usize,
    ) {
        let hour = chrono::Local::now().hour();
        let greeting = match hour {
            5..=11 => "早上好",
            12..=13 => "中午好",
            14..=17 => "下午好",
            18..=22 => "晚上好",
            _ => "夜深了",
        };
        let hero_bg = Color32::from_rgba_unmultiplied(p.primary.r(), p.primary.g(), p.primary.b(), 14);
        let hero_resp = Frame::new()
            .fill(p.bg_card)
            .stroke(Stroke::new(1.0, p.primary_border))
            .corner_radius(CornerRadius::same(12))
            .shadow(card_shadow(p))
            .inner_margin(Margin::symmetric(18, 16))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    icon_badge(ui, Icon::Sparkles, p.primary, 40.0);
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.label(
                            RichText::new(format!("{greeting}，欢迎回到 Kiro Manager Lite"))
                                .size(19.5)
                                .strong()
                                .color(p.text_primary),
                        );
                        ui.label(
                            RichText::new(format!(
                                "统一管理 {acc_count} 个 Kiro 账号与 {key_count} 个 API Key 凭据 · 实时掌握额度与本地反代状态"
                            ))
                            .size(12.5)
                            .color(p.text_muted),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        badge_pill(ui, &format!("v{}", env!("CARGO_PKG_VERSION")), p.primary);
                        badge_pill(ui, "Pure Rust", p.success);
                    });
                });
            });
        if ui.is_rect_visible(hero_resp.response.rect) {
            let wash_w = (hero_resp.response.rect.width() * 0.28).min(240.0);
            let wash_rect = Rect::from_min_size(
                hero_resp.response.rect.min,
                vec2(wash_w, hero_resp.response.rect.height()),
            );
            ui.painter()
                .rect_filled(wash_rect, CornerRadius::same(12), hero_bg);
        }
    }
}

fn aggregate_account_quota(accounts: &[&Account]) -> QuotaAggregate {
    let mut agg = QuotaAggregate::default();
    for acc in accounts {
        if acc.status == "banned" || acc.usage.limit <= 0.0 {
            continue;
        }
        agg.valid_count += 1;
        agg.total_limit += acc.usage.limit;
        if acc.usage.current > acc.usage.limit {
            agg.has_over = true;
        }
        agg.total_used += acc.usage.current.clamp(0.0, acc.usage.limit);
    }
    agg
}

fn aggregate_key_quota(keys: &[&KeyEntry]) -> QuotaAggregate {
    let mut agg = QuotaAggregate::default();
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
        if used > limit {
            agg.has_over = true;
        }
        agg.total_used += used.clamp(0.0, limit);
    }
    agg
}

fn render_quota_stats_card(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    title: &str,
    agg: &QuotaAggregate,
    precision: bool,
) {
    section_card(ui, p, |ui| {
        ui.horizontal(|ui| {
            section_header(ui, p, Icon::Activity, p.primary, title, "");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                badge_pill(ui, &format!("{} 个有效凭据", agg.valid_count), p.info);
            });
        });
        ui.add_space(10.0);

        let pct = agg.percent();
        quota_bar(ui, p, agg.total_used, agg.total_limit, 10.0);
        ui.add_space(10.0);

        ui.columns(4, |cols| {
            mini_stat(
                &mut cols[0],
                p,
                "总额度",
                &format_credits(Some(agg.total_limit), precision),
                p.text_primary,
            );
            mini_stat(
                &mut cols[1],
                p,
                "已使用",
                &format_credits(Some(agg.total_used), precision),
                p.warning,
            );
            mini_stat(
                &mut cols[2],
                p,
                "可用额度",
                &format_credits(Some(agg.available()), precision),
                p.success,
            );
            mini_stat(
                &mut cols[3],
                p,
                "使用率",
                &format!("{pct:.1}%"),
                usage_color(pct / 100.0),
            );
        });

        if agg.has_over {
            ui.add_space(8.0);
            Frame::new()
                .fill(Color32::from_rgba_unmultiplied(
                    p.warning.r(),
                    p.warning.g(),
                    p.warning.b(),
                    22,
                ))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(10, 5))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("存在超额或降级凭据，统计中已按单账号上限截断超额部分")
                            .small()
                            .color(p.warning),
                    );
                });
        }
    });
}

fn mini_stat(ui: &mut egui::Ui, p: &ThemePalette, label: &str, value: &str, color: Color32) {
    Frame::new()
        .fill(p.bg_block)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(label).small().color(p.text_muted));
            ui.add_space(2.0);
            ui.label(RichText::new(value).size(14.5).strong().color(color));
        });
}

fn render_active_account_card(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    kind_title: &str,
    acc: &Account,
    settings: &AppSettings,
) -> bool {
    let resp = Frame::new()
        .fill(p.bg_card)
        .stroke(Stroke::new(1.2, p.primary_border))
        .corner_radius(CornerRadius::same(12))
        .shadow(card_shadow(p))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            let top = ui.max_rect();
            ui.painter().rect_filled(
                Rect::from_min_size(pos2(top.min.x + 12.0, top.min.y - 14.0), vec2(42.0, 3.0)),
                CornerRadius::same(2),
                p.primary,
            );
            let (st_text, st_col) = status_badge(&acc.status);
            let (sub_text, sub_col) =
                subscription_badge(&acc.subscription.sub_type, acc.subscription.title.as_deref());
            let (idp_text, idp_col) = idp_badge(&acc.idp);
            let (tok_text, tok_col) = token_life_label(acc.credentials.expires_at);
            let pct = (acc.usage.percent_used * 100.0).clamp(0.0, 100.0);

            ui.horizontal(|ui| {
                ui.label(RichText::new(kind_title).small().strong().color(p.primary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    status_dot_pill(ui, st_text, st_col);
                    badge_pill(ui, &sub_text, sub_col);
                });
            });
            ui.add_space(4.0);

            ui.label(
                RichText::new(account_display_title(acc, settings))
                    .size(15.0)
                    .strong()
                    .color(p.text_primary),
            );
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(account_display_email(acc, settings))
                        .small()
                        .color(p.text_muted),
                );
                badge_pill(ui, idp_text, idp_col);
            });

            ui.add_space(6.0);
            render_segmented_bar(
                ui,
                p,
                pct,
                32,
                8.0,
                usage_color(acc.usage.percent_used),
            );
            ui.add_space(4.0);

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format_credits_pair(
                        Some(acc.usage.current),
                        Some(acc.usage.limit),
                        settings.usage_precision,
                        true,
                    ))
                    .small()
                    .strong(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{pct:.1}%"))
                            .small()
                            .color(usage_color(acc.usage.percent_used)),
                    );
                });
            });

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(tok_text).small().color(tok_col));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("检查: {}", format_checked_at(acc.last_checked_at)))
                            .small()
                            .color(p.text_muted),
                    );
                });
            });

            if let Some(err) = acc.last_error.as_deref().filter(|s| !s.trim().is_empty()) {
                let short: String = err.chars().take(48).collect();
                ui.label(RichText::new(short).small().color(p.danger))
                    .on_hover_text(err);
            }
        })
        .response
        .interact(egui::Sense::click())
        .on_hover_text("点击打开账号详情抽屉");
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

fn render_external_cli_card(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    cli: &KiroCliActive,
) -> bool {
    let resp = Frame::new()
        .fill(p.bg_card)
        .stroke(Stroke::new(1.0, p.info))
        .corner_radius(CornerRadius::same(12))
        .shadow(card_shadow(p))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Kiro CLI · Crew").small().strong().color(p.info));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    status_dot_pill(ui, "本机已登录", p.info);
                });
            });
            ui.add_space(6.0);
            let email = cli.email.as_deref().unwrap_or("未绑定到账本的 CLI 会话");
            ui.label(RichText::new(email).strong().color(p.text_primary));
            if let Some(at) = &cli.account_type {
                ui.label(RichText::new(format!("类型: {at}")).small().color(p.text_muted));
            }
            ui.add_space(6.0);
            ui.label(
                RichText::new("该 CLI 登录会话不在当前账号列表中，点击前往账户管理同步或切换 →")
                    .small()
                    .color(p.text_muted),
            );
        })
        .response
        .interact(egui::Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

fn render_active_key_card(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    key: &KeyEntry,
    gateway_enabled: bool,
    settings: &AppSettings,
) -> bool {
    let border_col = if gateway_enabled {
        Color32::from_rgba_unmultiplied(p.success.r(), p.success.g(), p.success.b(), 120)
    } else {
        p.border
    };
    let resp = Frame::new()
        .fill(p.bg_card)
        .stroke(Stroke::new(1.2, border_col))
        .corner_radius(CornerRadius::same(12))
        .shadow(card_shadow(p))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            let (st_text, st_col) = key_status_badge(key);
            let total = key.total_credits.unwrap_or(0.0);
            let used = key.used_credits.unwrap_or(0.0);
            let ratio = if total > 0.0 {
                (used / total).clamp(0.0, 1.0)
            } else {
                0.0
            };

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Kiro API Key（网关）")
                        .small()
                        .strong()
                        .color(p.primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    badge_pill(ui, st_text, st_col);
                    status_dot_pill(
                        ui,
                        if gateway_enabled { "网关已启用" } else { "网关未启用" },
                        if gateway_enabled { p.success } else { p.text_muted },
                    );
                });
            });
            ui.add_space(4.0);

            let shown_key = display_key(&key.key, settings.privacy_mode);
            ui.label(RichText::new(shown_key).strong().monospace().color(p.text_primary));
            let sub_meta = [
                key.email.as_deref().unwrap_or(""),
                key.tier.as_deref().or(key.subscription.as_deref()).unwrap_or(""),
                &key.region,
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
            if !sub_meta.is_empty() {
                ui.label(RichText::new(sub_meta).small().color(p.text_muted));
            }

            ui.add_space(6.0);
            render_segmented_bar(ui, p, ratio * 100.0, 32, 8.0, usage_color(ratio));
            ui.add_space(4.0);

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format_credits_pair(
                        key.used_credits,
                        key.total_credits,
                        settings.usage_precision,
                        true,
                    ))
                    .small()
                    .strong(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{:.1}%", ratio * 100.0))
                            .small()
                            .color(usage_color(ratio)),
                    );
                });
            });

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if key.next_reset_at.is_some() {
                    ui.label(
                        RichText::new(format!("重置: {}", format_countdown(key.next_reset_at)))
                            .small()
                            .color(p.text_muted),
                    );
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("检查: {}", format_checked_at(key.last_checked_at)))
                            .small()
                            .color(p.text_muted),
                    );
                });
            });

            if let Some(err) = key
                .last_error
                .as_deref()
                .or(key.last_chat_error.as_deref())
                .filter(|s| !s.trim().is_empty())
            {
                let short: String = err.chars().take(48).collect();
                ui.label(RichText::new(short).small().color(p.danger))
                    .on_hover_text(err);
            }
        })
        .response
        .interact(egui::Sense::click())
        .on_hover_text("点击前往 API Key 管理");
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
    action_hint: &str,
) -> bool {
    let resp = Frame::new()
        .fill(p.bg_card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(12))
        .shadow(card_shadow(p))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).small().strong().color(p.text_muted));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    status_dot_pill(ui, "未激活", p.text_muted);
                });
            });
            ui.add_space(16.0);
            ui.label(RichText::new(empty_desc).small().color(p.text_muted));
            ui.add_space(12.0);
            ui.label(RichText::new(action_hint).small().strong().color(p.primary));
        })
        .response
        .interact(egui::Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}
