// Kiro Manager Lite 原生 GUI 主应用壳：导航栏、标题栏、事件泵、托盘/关闭拦截、模态窗、提示条
use crate::desktop::{menu, tray, window_mac};
use crate::events::{drain, register_repaint, toast, AppEvent};
use crate::memory::trim_idle_memory;
use crate::runtime::spawn;
use crate::store::{get_account_data, get_account_data_arc, get_settings, set_account_data, set_settings};
use crate::types::{is_account_trashed, AppSettings, SwitchAccountInput};
use crate::ui::fonts::setup_fonts;
use crate::ui::helpers::{display_email, display_key, display_note, format_countdown};
use crate::ui::icons::{draw_icon, paint_icon, Icon};
use crate::ui::modals::{account_modals, global_modals, key_modals, proxy_modals};
use crate::ui::theme::{apply_theme, resolve_is_dark, ThemePalette};
use crate::ui::views::context::{AppRoute, UiAction, UiShared};
use crate::ui::views::{about, accounts, home, keys, logs, proxy, settings, tools};
use crate::ui::widgets::{card_shadow, status_dot_pill};
use crate::utils::now_ms;
use crate::IS_QUITTING;
use egui::{Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke, Vec2};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

static APP_LOGO_PNG: &[u8] = include_bytes!("../../resources/tray/app.png");
static STARTUP_UPDATE_CHECKED: AtomicBool = AtomicBool::new(false);
static LAST_ROUTE: OnceLock<Mutex<AppRoute>> = OnceLock::new();

fn last_route_lock() -> &'static Mutex<AppRoute> {
    LAST_ROUTE.get_or_init(|| Mutex::new(AppRoute::Home))
}

fn load_last_route() -> AppRoute {
    *last_route_lock().lock().unwrap()
}

fn save_last_route(route: AppRoute) {
    *last_route_lock().lock().unwrap() = route;
}

pub fn current_last_route_name() -> &'static str {
    load_last_route().as_name()
}

pub fn set_initial_route_by_name(name: &str) {
    if let Some(r) = AppRoute::from_name(name) {
        save_last_route(r);
    }
}

#[derive(Clone)]
pub struct ToastItem {
    level: String,
    message: String,
    expires_at: Instant,
}

pub struct KiroApp {
    pub route: AppRoute,
    pub settings: AppSettings,
    pub palette: ThemePalette,
    pub logo_tex: Option<egui::TextureHandle>,
    pub main_thread_init: bool,
    pub window_hidden: bool,
    pub launched_at: Instant,
    pub startup_trimmed: bool,
    pub reopen_focus_frames: u8,
    pub last_idle_trim: Instant,
    pub toasts: Vec<ToastItem>,

    pub home: home::HomeViewState,
    pub accounts: accounts::AccountsViewState,
    pub keys: keys::KeysViewState,
    pub proxy: proxy::ProxyViewState,
    pub tools: tools::ToolsViewState,
    pub logs: logs::LogsViewState,
    pub settings_view: settings::SettingsViewState,
    pub about: about::AboutViewState,

    pub account_modals: account_modals::AccountModalsState,
    pub key_modals: key_modals::KeyModalsState,
    pub proxy_modals: proxy_modals::ProxyModalsState,
    pub global_modals: global_modals::GlobalModalsState,
}

impl KiroApp {
    pub fn new(cc: &eframe::CreationContext<'_>, is_reopen: bool) -> Self {
        let ctx = &cc.egui_ctx;
        setup_fonts(ctx);
        let repaint_ctx = ctx.clone();
        register_repaint(Arc::new(move || {
            repaint_ctx.request_repaint();
        }));

        let settings = get_settings();
        let palette = apply_theme(ctx, &settings);

        let logo_tex = image::load_from_memory(APP_LOGO_PNG).ok().map(|img| {
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let color_image = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            ctx.load_texture("kiro_brand_logo", color_image, egui::TextureOptions::LINEAR)
        });

        let mut global_modals = global_modals::GlobalModalsState::default();
        if !STARTUP_UPDATE_CHECKED.swap(true, Ordering::SeqCst) {
            global_modals.start_startup_update_check();
        }
        ctx.request_repaint_after(Duration::from_secs(6));
        let now = Instant::now();

        Self {
            route: load_last_route(),
            settings,
            palette,
            logo_tex,
            main_thread_init: false,
            window_hidden: false,
            launched_at: now,
            startup_trimmed: false,
            reopen_focus_frames: if is_reopen { 2 } else { 0 },
            last_idle_trim: now,
            toasts: Vec::new(),
            home: home::HomeViewState::default(),
            accounts: accounts::AccountsViewState::default(),
            keys: keys::KeysViewState::default(),
            proxy: proxy::ProxyViewState::default(),
            tools: tools::ToolsViewState::default(),
            logs: logs::LogsViewState::default(),
            settings_view: settings::SettingsViewState::default(),
            about: about::AboutViewState::default(),
            account_modals: account_modals::AccountModalsState::default(),
            key_modals: key_modals::KeyModalsState::default(),
            proxy_modals: proxy_modals::ProxyModalsState::default(),
            global_modals,
        }
    }

    fn sync_theme(&mut self, ctx: &egui::Context) {
        self.palette = apply_theme(ctx, &self.settings);
    }

    fn hide_to_tray(&mut self, ctx: &egui::Context) {
        save_last_route(self.route);
        #[cfg(not(target_os = "windows"))]
        {
            crate::HIDE_TO_TRAY_REQUESTED.store(true, Ordering::SeqCst);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx.request_repaint();
        }
        #[cfg(target_os = "windows")]
        {
            self.window_hidden = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            window_mac::set_dock_visible(false);
            trim_idle_memory();
            self.last_idle_trim = Instant::now();
        }
    }

    fn show_from_tray(&mut self, ctx: &egui::Context) {
        self.window_hidden = false;
        window_mac::show_and_focus_main_window();
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }

    fn handle_tray_action(&self, action: &str) {
        match action {
            "refresh" => {
                let data = get_account_data_arc();
                let Some(active) = data.accounts.iter().find(|a| a.is_active).cloned() else {
                    toast("info", "当前没有登录中的账号");
                    return;
                };
                spawn(async move {
                    match crate::accounts::check_account_status(&active).await {
                        Ok(snap) => {
                            let mut store_data = get_account_data();
                            if let Some(a) = store_data.accounts.iter_mut().find(|x| x.id == active.id)
                            {
                                a.subscription = snap.subscription;
                                a.usage = snap.usage;
                                a.status = "active".to_string();
                                a.last_error = None;
                                a.last_checked_at = Some(now_ms());
                            }
                            set_account_data(store_data);
                            toast("success", "当前账号信息已刷新");
                        }
                        Err(e) => {
                            toast("error", format!("刷新失败：{}", e.message));
                        }
                    }
                });
            }
            "switch-next" => {
                let data = get_account_data_arc();
                let usable: Vec<_> = data
                    .accounts
                    .iter()
                    .filter(|a| a.status == "active" && !is_account_trashed(a))
                    .cloned()
                    .collect();
                if usable.is_empty() {
                    toast("info", "没有可切换的正常账号");
                    return;
                }
                let cur_idx = usable.iter().position(|a| a.is_active);
                let next_idx = cur_idx.map(|i| (i + 1) % usable.len()).unwrap_or(0);
                let next = usable[next_idx].clone();
                if next.is_active {
                    toast("info", "没有其它可切换的账号");
                    return;
                }
                let auth_method = if next.idp == "Github" || next.idp == "Google" {
                    "social"
                } else {
                    "IdC"
                }
                .to_string();
                let input = SwitchAccountInput {
                    account_id: next.id.clone(),
                    access_token: next.credentials.access_token.clone(),
                    refresh_token: next.credentials.refresh_token.clone(),
                    client_id: next.credentials.client_id.clone(),
                    client_secret: next.credentials.client_secret.clone(),
                    region: next.credentials.region.clone(),
                    start_url: next.credentials.start_url.clone(),
                    auth_method: Some(auth_method),
                    provider: Some(next.idp.clone()),
                    profile_arn: next
                        .profile_arn
                        .clone()
                        .or_else(|| next.credentials.profile_arn.clone()),
                };
                spawn(async move {
                    match crate::accounts::switch_account(input).await {
                        Ok(res) => {
                            let mut store_data = get_account_data();
                            for a in &mut store_data.accounts {
                                if a.id == next.id {
                                    a.is_active = true;
                                    a.last_used_at = now_ms();
                                    a.status = "active".to_string();
                                    a.last_error = None;
                                    if let Some(ref arn) = res.profile_arn {
                                        a.profile_arn = Some(arn.clone());
                                    }
                                    a.credentials.access_token = res.access_token.clone();
                                    if !res.refresh_token.is_empty() {
                                        a.credentials.refresh_token = res.refresh_token.clone();
                                    }
                                    a.credentials.expires_at = now_ms() + res.expires_in * 1000;
                                } else {
                                    a.is_active = false;
                                }
                            }
                            store_data.active_account_id = Some(next.id.clone());
                            set_account_data(store_data);
                            toast(
                                "success",
                                format!("已切换到 {}，重启 Kiro IDE 后生效", next.email),
                            );
                        }
                        Err(e) => {
                            toast("error", format!("切换失败：{}", e.message));
                        }
                    }
                });
            }
            _ => {}
        }
    }

    fn process_actions(&mut self, ctx: &egui::Context, actions: Vec<UiAction>) {
        for act in actions {
            match act {
                UiAction::Navigate(route) => {
                    self.route = route;
                }
                UiAction::ApplyThemeSettings => {
                    self.settings = get_settings();
                    self.sync_theme(ctx);
                    crate::apply_runtime_settings(&self.settings);
                    tray::refresh_tray_main_thread();
                }
                UiAction::OpenAccountModal(req) => {
                    self.account_modals.open(req);
                }
                UiAction::OpenKeyModal(req) => {
                    self.key_modals.open(req);
                }
                UiAction::OpenProxyModal(req) => {
                    self.proxy_modals.open(req);
                }
                UiAction::OpenUpdateModal => {
                    self.global_modals.open_update();
                }
                UiAction::OpenRefreshLogs { scope } => {
                    self.global_modals.open_refresh_logs(scope);
                }
                UiAction::OpenRefreshDetail { log_id } => {
                    self.global_modals.open_refresh_detail(log_id);
                }
                UiAction::HideToTray => {
                    self.hide_to_tray(ctx);
                }
                UiAction::RequestQuit => {
                    IS_QUITTING.store(true, Ordering::SeqCst);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    ctx.request_repaint();
                }
            }
        }
    }

    fn route_icon(route: AppRoute) -> Icon {
        match route {
            AppRoute::Home => Icon::Home,
            AppRoute::Accounts => Icon::Users,
            AppRoute::Keys => Icon::Key,
            AppRoute::Proxy => Icon::Globe,
            AppRoute::Tools => Icon::Wrench,
            AppRoute::Logs => Icon::FileText,
            AppRoute::Settings => Icon::Settings,
            AppRoute::About => Icon::Info,
        }
    }

    fn route_short_label(route: AppRoute) -> &'static str {
        match route {
            AppRoute::Home => "主页",
            AppRoute::Accounts => "账户管理",
            AppRoute::Keys => "API Key 管理",
            AppRoute::Proxy => "本地反代",
            AppRoute::Tools => "常用工具",
            AppRoute::Logs => "系统日志",
            AppRoute::Settings => "设置",
            AppRoute::About => "关于",
        }
    }

    fn render_sidebar_nav_item(
        &self,
        ui: &mut egui::Ui,
        collapsed: bool,
        icon: Icon,
        label: &str,
        badge_count: Option<usize>,
        active: bool,
    ) -> egui::Response {
        let row_h = 36.0;
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, row_h), egui::Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            let hovered = resp.hovered();
            if active {
                p.rect_filled(rect, CornerRadius::same(9), self.palette.primary_soft);
                let bar_rect = egui::Rect::from_min_size(
                    egui::pos2(rect.min.x + 2.0, rect.min.y + 8.0),
                    Vec2::new(3.0, row_h - 16.0),
                );
                p.rect_filled(bar_rect, CornerRadius::same(2), self.palette.primary);
            } else if hovered {
                p.rect_filled(rect, CornerRadius::same(9), self.palette.bg_card_hover);
            }

            let fg = if active {
                self.palette.primary
            } else if hovered {
                self.palette.text_primary
            } else {
                self.palette.text_secondary
            };

            let icon_sz = 16.0;
            if collapsed {
                let ir = egui::Rect::from_center_size(rect.center(), Vec2::splat(icon_sz));
                paint_icon(p, ir, icon, fg);
            } else {
                let ir = egui::Rect::from_min_size(
                    egui::pos2(rect.min.x + 12.0, rect.center().y - icon_sz * 0.5),
                    Vec2::splat(icon_sz),
                );
                paint_icon(p, ir, icon, fg);
                let font = egui::FontId::proportional(13.5);
                let galley = p.layout_no_wrap(label.to_string(), font, fg);
                p.galley(
                    egui::pos2(ir.max.x + 10.0, rect.center().y - galley.size().y * 0.5),
                    galley,
                    fg,
                );
                if let Some(cnt) = badge_count.filter(|&n| n > 0) {
                    let pill_txt = cnt.to_string();
                    let pill_galley = p.layout_no_wrap(
                        pill_txt,
                        egui::FontId::proportional(11.0),
                        if active {
                            self.palette.primary
                        } else {
                            self.palette.text_muted
                        },
                    );
                    let pw = (pill_galley.size().x + 12.0).max(22.0);
                    let ph = 18.0;
                    let pr = egui::Rect::from_min_size(
                        egui::pos2(rect.max.x - 8.0 - pw, rect.center().y - ph * 0.5),
                        Vec2::new(pw, ph),
                    );
                    let pbg = if active {
                        Color32::from_rgba_unmultiplied(
                            self.palette.primary.r(),
                            self.palette.primary.g(),
                            self.palette.primary.b(),
                            38,
                        )
                    } else {
                        self.palette.bg_block
                    };
                    p.rect_filled(pr, CornerRadius::same(9), pbg);
                    let gx = pr.center().x - pill_galley.size().x * 0.5;
                    let gy = pr.center().y - pill_galley.size().y * 0.5;
                    p.galley(egui::pos2(gx, gy), pill_galley, fg);
                }
            }
        }
        if collapsed {
            resp.clone().on_hover_text(label)
        } else {
            resp
        }
    }

    fn render_nav_sidebar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let collapsed = self.settings.sidebar_collapsed;
        let width = if collapsed { 72.0 } else { 224.0 };
        egui::Panel::left("app_sidebar")
            .resizable(false)
            .exact_size(width)
            .frame(
                Frame::new()
                    .fill(self.palette.bg_sidebar)
                    .stroke(Stroke::new(1.0, self.palette.border))
                    .inner_margin(Margin::symmetric(10, 14)),
            )
            .show(ui, |ui| {
                // Brand header
                ui.horizontal(|ui| {
                    if collapsed {
                        ui.add_space(((ui.available_width() - 34.0) * 0.5).max(0.0));
                    }
                    if let Some(ref tex) = self.logo_tex {
                        let img_btn = ui.add(
                            egui::Button::image(
                                egui::Image::new(tex)
                                    .fit_to_exact_size(Vec2::splat(34.0))
                                    .corner_radius(CornerRadius::same(9)),
                            )
                            .frame(false),
                        );
                        if img_btn.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if img_btn.on_hover_text("回到主页").clicked() {
                            self.route = AppRoute::Home;
                        }
                    }
                    if !collapsed {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.label(
                                RichText::new("Kiro Lite")
                                    .size(14.5)
                                    .strong()
                                    .color(self.palette.text_primary),
                            );
                            ui.label(
                                RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                                    .size(11.0)
                                    .color(self.palette.text_muted),
                            );
                        });
                        if self.global_modals.has_update() {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("新版本")
                                                .size(10.5)
                                                .strong()
                                                .color(Color32::WHITE),
                                        )
                                        .fill(self.palette.danger)
                                        .corner_radius(CornerRadius::same(9)),
                                    )
                                    .clicked()
                                {
                                    self.global_modals.open_update();
                                }
                            });
                        }
                    }
                });

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(8.0);

                let account_count = get_account_data_arc()
                    .accounts
                    .iter()
                    .filter(|a| !is_account_trashed(a))
                    .count();
                let key_count = crate::gateway::service::load_keys().keys.len();

                ui.spacing_mut().item_spacing.y = 3.0;
                for (route, badge) in [
                    (AppRoute::Home, None),
                    (AppRoute::Accounts, Some(account_count)),
                    (AppRoute::Keys, Some(key_count)),
                    (AppRoute::Proxy, None),
                ] {
                    let active = self.route == route;
                    if self
                        .render_sidebar_nav_item(
                            ui,
                            collapsed,
                            Self::route_icon(route),
                            Self::route_short_label(route),
                            badge,
                            active,
                        )
                        .clicked()
                    {
                        self.route = route;
                    }
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                for route in [AppRoute::Tools, AppRoute::Logs] {
                    let active = self.route == route;
                    if self
                        .render_sidebar_nav_item(
                            ui,
                            collapsed,
                            Self::route_icon(route),
                            Self::route_short_label(route),
                            None,
                            active,
                        )
                        .clicked()
                    {
                        self.route = route;
                    }
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                for route in [AppRoute::Settings, AppRoute::About] {
                    let active = self.route == route;
                    if self
                        .render_sidebar_nav_item(
                            ui,
                            collapsed,
                            Self::route_icon(route),
                            Self::route_short_label(route),
                            None,
                            active,
                        )
                        .clicked()
                    {
                        self.route = route;
                    }
                }

                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    let collapse_icon = if collapsed {
                        Icon::SidebarExpand
                    } else {
                        Icon::SidebarCollapse
                    };
                    let collapse_lbl = if collapsed { "展开侧栏" } else { "收起侧栏" };
                    if self
                        .render_sidebar_nav_item(ui, collapsed, collapse_icon, collapse_lbl, None, false)
                        .clicked()
                    {
                        self.settings = set_settings(json!({ "sidebarCollapsed": !collapsed }));
                    }

                    let is_dark = resolve_is_dark(ctx, &self.settings.theme_mode);
                    let (theme_icon, theme_lbl) = if is_dark {
                        (Icon::Sun, "浅色模式")
                    } else {
                        (Icon::Moon, "深色模式")
                    };
                    if self
                        .render_sidebar_nav_item(ui, collapsed, theme_icon, theme_lbl, None, false)
                        .clicked()
                    {
                        let next_mode = if is_dark { "light" } else { "dark" };
                        self.settings = set_settings(json!({ "themeMode": next_mode }));
                        self.sync_theme(ctx);
                    }
                    ui.separator();
                });
            });
    }

    fn render_top_nav(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::Panel::top("app_topnav")
            .exact_size(52.0)
            .frame(
                Frame::new()
                    .fill(self.palette.bg_sidebar)
                    .stroke(Stroke::new(1.0, self.palette.border))
                    .inner_margin(Margin::symmetric(16, 8)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    if let Some(ref tex) = self.logo_tex {
                        let btn = ui.add(
                            egui::Button::image(
                                egui::Image::new(tex)
                                    .fit_to_exact_size(Vec2::splat(28.0))
                                    .corner_radius(CornerRadius::same(7)),
                            )
                            .frame(false),
                        );
                        if btn.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if btn.clicked() {
                            self.route = AppRoute::Home;
                        }
                    }
                    if self.global_modals.has_update()
                        && ui
                            .add(
                                egui::Button::new(
                                    RichText::new("新版本").size(10.5).strong().color(Color32::WHITE),
                                )
                                .fill(self.palette.danger)
                                .corner_radius(CornerRadius::same(8)),
                            )
                            .clicked()
                    {
                        self.global_modals.open_update();
                    }

                    let account_count = get_account_data_arc()
                        .accounts
                        .iter()
                        .filter(|a| !is_account_trashed(a))
                        .count();
                    let key_count = crate::gateway::service::load_keys().keys.len();

                    for (route, label) in [
                        (AppRoute::Home, "主页".to_string()),
                        (
                            AppRoute::Accounts,
                            if account_count > 0 {
                                format!("账户管理 · {account_count}")
                            } else {
                                "账户管理".to_string()
                            },
                        ),
                        (
                            AppRoute::Keys,
                            if key_count > 0 {
                                format!("API Key · {key_count}")
                            } else {
                                "API Key".to_string()
                            },
                        ),
                        (AppRoute::Proxy, "本地反代".to_string()),
                        (AppRoute::Tools, "常用工具".to_string()),
                        (AppRoute::Logs, "系统日志".to_string()),
                        (AppRoute::Settings, "设置".to_string()),
                        (AppRoute::About, "关于".to_string()),
                    ] {
                        let active = self.route == route;
                        let color = if active {
                            self.palette.primary
                        } else {
                            self.palette.text_secondary
                        };
                        let fill = if active {
                            self.palette.primary_soft
                        } else {
                            Color32::TRANSPARENT
                        };
                        let stroke = if active {
                            Stroke::new(1.0, self.palette.primary_border)
                        } else {
                            Stroke::NONE
                        };
                        let resp = ui.add(
                            egui::Button::new(RichText::new(label).color(color))
                                .fill(fill)
                                .stroke(stroke)
                                .corner_radius(CornerRadius::same(8)),
                        );
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if resp.clicked() {
                            self.route = route;
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let is_dark = resolve_is_dark(ctx, &self.settings.theme_mode);
                        let (ic, lbl) = if is_dark {
                            (Icon::Sun, "浅色")
                        } else {
                            (Icon::Moon, "深色")
                        };
                        if crate::ui::icons::icon_label_button(ui, ic, lbl, &self.palette, false)
                            .clicked()
                        {
                            let next_mode = if is_dark { "light" } else { "dark" };
                            self.settings = set_settings(json!({ "themeMode": next_mode }));
                            self.sync_theme(ctx);
                        }
                    });
                });
            });
    }

    fn render_titlebar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        egui::Panel::top("app_titlebar")
            .exact_size(48.0)
            .frame(
                Frame::new()
                    .fill(self.palette.bg_card)
                    .stroke(Stroke::new(1.0, self.palette.border))
                    .inner_margin(Margin::symmetric(20, 8)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    draw_icon(ui, Self::route_icon(self.route), 17.0, self.palette.primary);
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(self.route.title())
                            .size(16.0)
                            .strong()
                            .color(self.palette.text_primary),
                    );

                    let acc_sched = crate::accounts::scheduler::scheduler_snapshot();
                    for (lane, task) in [
                        (crate::accounts::scheduler::AccountLane::Key, &acc_sched.key_task),
                        (
                            crate::accounts::scheduler::AccountLane::Usage,
                            &acc_sched.usage_task,
                        ),
                    ] {
                        if task.running {
                            let throttle = task
                                .throttle_until
                                .map(|u| format!(" · 暂停 {}", format_countdown(Some(u))))
                                .unwrap_or_default();
                            let text = format!("{} ({}/{}){throttle}", task.label, task.done, task.total);
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(text).size(12.0).color(self.palette.primary),
                                    )
                                    .fill(self.palette.primary_soft)
                                    .stroke(Stroke::new(1.0, self.palette.primary_border))
                                    .corner_radius(CornerRadius::same(12)),
                                )
                                .clicked()
                            {
                                if let Some(ref lid) = task.log_id {
                                    actions.push(UiAction::OpenRefreshDetail {
                                        log_id: lid.clone(),
                                    });
                                }
                            }
                            if ui
                                .small_button(if task.aborting { "停止中…" } else { "停止" })
                                .on_hover_text("终止本轮任务")
                                .clicked()
                            {
                                crate::accounts::scheduler::cancel_task(lane);
                            }
                        }
                    }

                    let key_sched = crate::gateway::scheduler::scheduler_snapshot();
                    if key_sched.running {
                        let throttle = key_sched
                            .throttle_until
                            .map(|u| format!(" · 暂停 {}", format_countdown(Some(u))))
                            .unwrap_or_default();
                        let text = format!(
                            "API Key 刷新 ({}/{}){throttle}",
                            key_sched.done, key_sched.total
                        );
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(text).size(12.0).color(self.palette.primary),
                                )
                                .fill(self.palette.primary_soft)
                                .stroke(Stroke::new(1.0, self.palette.primary_border))
                                .corner_radius(CornerRadius::same(12)),
                            )
                            .clicked()
                        {
                            if let Some(ref lid) = key_sched.log_id {
                                actions.push(UiAction::OpenRefreshDetail {
                                    log_id: lid.clone(),
                                });
                            }
                        }
                        if ui
                            .small_button(if key_sched.aborting {
                                "停止中…"
                            } else {
                                "停止"
                            })
                            .on_hover_text("终止 API Key 刷新")
                            .clicked()
                        {
                            crate::gateway::scheduler::cancel_sync();
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.route == AppRoute::Accounts {
                            let data = get_account_data_arc();
                            let privacy_email = self.settings.privacy_mode
                                && self.settings.account_privacy_fields.iter().any(|f| f == "email");
                            if let Some(active) = data.accounts.iter().find(|a| a.is_active) {
                                let label = display_email(&active.email, privacy_email);
                                status_dot_pill(ui, &format!("IDE 当前: {label}"), self.palette.success);
                            } else {
                                status_dot_pill(ui, "IDE 当前未登录", self.palette.text_muted);
                            }
                        } else if self.route == AppRoute::Keys {
                            let key_data = crate::gateway::service::load_keys();
                            let mask_key = self.settings.privacy_mode
                                && self.settings.key_privacy_fields.iter().any(|f| f == "apiKey");
                            let mask_note = self.settings.privacy_mode
                                && self.settings.key_privacy_fields.iter().any(|f| f == "note");
                            if let Some(active) = key_data
                                .active_key_id
                                .as_deref()
                                .and_then(|id| key_data.keys.iter().find(|k| k.id == id))
                            {
                                let k = display_key(&active.key, mask_key);
                                let n = display_note(active.note.as_deref(), mask_note);
                                let txt = if n.is_empty() { k } else { format!("{n} · {k}") };
                                status_dot_pill(ui, &format!("网关当前 Key: {txt}"), self.palette.primary);
                            }
                        }
                    });
                });
            });
    }

    fn render_toasts(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.toasts.retain(|t| t.expires_at > now);
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::NULL.with("kal_toasts"))
            .anchor(egui::Align2::CENTER_TOP, Vec2::new(0.0, 16.0))
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    for toast_item in self.toasts.iter().rev().take(4) {
                        let (icon, color) = match toast_item.level.as_str() {
                            "success" => (Icon::Check, self.palette.success),
                            "error" => (Icon::AlertTriangle, self.palette.danger),
                            "warn" | "warning" => (Icon::AlertTriangle, self.palette.warning),
                            _ => (Icon::Info, self.palette.info),
                        };
                        let border_col = Color32::from_rgba_unmultiplied(
                            color.r(),
                            color.g(),
                            color.b(),
                            110,
                        );
                        Frame::new()
                            .fill(self.palette.bg_card)
                            .stroke(Stroke::new(1.0, border_col))
                            .corner_radius(CornerRadius::same(10))
                            .shadow(card_shadow(&self.palette))
                            .inner_margin(Margin::symmetric(14, 9))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    draw_icon(ui, icon, 15.0, color);
                                    ui.label(
                                        RichText::new(&toast_item.message)
                                            .size(13.0)
                                            .color(self.palette.text_primary),
                                    );
                                });
                            });
                        ui.add_space(6.0);
                    }
                });
            });
    }
}

impl eframe::App for KiroApp {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        // 将字体图集纹理边长限制为 2048px（避免 Apple Silicon 16384px 分配 ~8.4MB 大块内存）
        raw_input.max_texture_side = Some(2048);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.main_thread_init {
            self.main_thread_init = true;
            window_mac::register_apple_event_url_handler();
            menu::setup_app_menu_main_thread();
            tray::set_tray_enabled_main_thread(self.settings.tray_enabled);
        }

        if self.reopen_focus_frames > 0 {
            self.reopen_focus_frames -= 1;
            if self.reopen_focus_frames == 0 {
                window_mac::show_and_focus_main_window();
            } else {
                ctx.request_repaint();
            }
        }

        if ctx.input(|i| i.viewport().close_requested())
            && !IS_QUITTING.load(Ordering::SeqCst)
            && !crate::HIDE_TO_TRAY_REQUESTED.load(Ordering::SeqCst)
        {
            self.settings = get_settings();
            match self.settings.close_action.as_str() {
                "quit" => {
                    IS_QUITTING.store(true, Ordering::SeqCst);
                }
                "ask" => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.global_modals.close_confirm_open = true;
                }
                _ => {
                    #[cfg(not(target_os = "windows"))]
                    {
                        save_last_route(self.route);
                        crate::HIDE_TO_TRAY_REQUESTED.store(true, Ordering::SeqCst);
                    }
                    #[cfg(target_os = "windows")]
                    {
                        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                        self.hide_to_tray(ctx);
                    }
                }
            }
        }

        let events = drain();
        let mut tray_dirty = false;
        for ev in events {
            match &ev {
                AppEvent::ShowMainWindow => {
                    self.show_from_tray(ctx);
                }
                AppEvent::HideToTray => {
                    self.hide_to_tray(ctx);
                }
                AppEvent::Navigate(target) => {
                    self.show_from_tray(ctx);
                    if let Some(r) = AppRoute::from_name(target) {
                        self.route = r;
                    }
                }
                AppEvent::TrayAction(action) => {
                    self.handle_tray_action(action);
                }
                AppEvent::ConfirmQuit => {
                    self.show_from_tray(ctx);
                    self.global_modals.quit_confirm_open = true;
                }
                AppEvent::ConfirmClose => {
                    self.show_from_tray(ctx);
                    self.global_modals.close_confirm_open = true;
                }
                AppEvent::AccountsChanged => {
                    tray_dirty = true;
                }
                AppEvent::Toast { level, message } => {
                    self.toasts.push(ToastItem {
                        level: level.clone(),
                        message: message.clone(),
                        expires_at: Instant::now() + Duration::from_secs(4),
                    });
                }
                _ => {}
            }

            self.home.on_event(&ev);
            self.accounts.on_event(&ev);
            self.keys.on_event(&ev);
            self.proxy.on_event(&ev);
            self.tools.on_event(&ev);
            self.logs.on_event(&ev);
            self.settings_view.on_event(&ev);
            self.about.on_event(&ev);
            self.account_modals.on_event(&ev);
            self.key_modals.on_event(&ev);
            self.proxy_modals.on_event(&ev);
            self.global_modals.on_event(&ev);
        }

        if tray_dirty {
            tray::refresh_tray_main_thread();
        }

        if !self.startup_trimmed && self.launched_at.elapsed() >= Duration::from_secs(5) {
            self.startup_trimmed = true;
            self.last_idle_trim = Instant::now();
            trim_idle_memory();
        }

        if self.last_idle_trim.elapsed() >= Duration::from_secs(60) {
            self.last_idle_trim = Instant::now();
            trim_idle_memory();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let mut actions = Vec::new();

        if self.settings.layout_mode == "top" {
            self.render_top_nav(ui, &ctx);
        } else {
            self.render_nav_sidebar(ui, &ctx);
        }
        self.render_titlebar(ui, &mut actions);

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(self.palette.bg_body)
                    .inner_margin(Margin::symmetric(24, 18)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let mut shared = UiShared {
                        palette: &self.palette,
                        actions: &mut actions,
                    };
                    match self.route {
                        AppRoute::Home => self.home.show(ui, &mut shared),
                        AppRoute::Accounts => self.accounts.show(ui, &mut shared),
                        AppRoute::Keys => self.keys.show(ui, &mut shared),
                        AppRoute::Proxy => self.proxy.show(ui, &mut shared),
                        AppRoute::Tools => self.tools.show(ui, &mut shared),
                        AppRoute::Logs => self.logs.show(ui, &mut shared),
                        AppRoute::Settings => self.settings_view.show(ui, &mut shared),
                        AppRoute::About => self.about.show(ui, &mut shared),
                    }
                });
            });

        {
            let mut shared = UiShared {
                palette: &self.palette,
                actions: &mut actions,
            };
            self.account_modals.show(&ctx, &mut shared);
            self.key_modals.show(&ctx, &mut shared);
            self.proxy_modals.show(&ctx, &mut shared);
            self.global_modals.show(&ctx, &mut shared);
        }

        self.process_actions(&ctx, actions);
        self.render_toasts(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        save_last_route(self.route);
        if crate::HIDE_TO_TRAY_REQUESTED.load(Ordering::SeqCst)
            && !IS_QUITTING.load(Ordering::SeqCst)
        {
            return;
        }
        IS_QUITTING.store(true, Ordering::SeqCst);
        tray::destroy_tray_main_thread();
        crate::shutdown_cleanup();
    }
}
