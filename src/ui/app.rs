// Kiro Manager Lite 原生 GUI 主应用壳：导航栏、标题栏、事件泵、托盘/关闭拦截、模态窗、提示条
use crate::desktop::{menu, tray, window_mac};
use crate::events::{drain, register_repaint, toast, AppEvent};
use crate::i18n::{t, t_fmt, tr};
use crate::memory::trim_idle_memory;
use crate::runtime::spawn;
use crate::store::{get_account_data, get_account_data_arc, get_settings, set_account_data, set_settings};
use crate::types::{is_account_trashed, AppSettings, SwitchAccountInput};
use crate::ui::fonts::setup_fonts;
use crate::ui::helpers::{display_email, display_key, display_note, format_countdown};
use crate::ui::icons::{draw_icon, paint_icon, Icon};
use crate::ui::modals::{account_modals, global_modals, key_modals, proxy_modals, relay_modals};
use crate::ui::theme::{apply_theme, resolve_is_dark, TagColor, ThemePalette};
use crate::ui::views::context::{AppRoute, UiAction, UiShared};
use crate::ui::views::{about, accounts, home, keys, logs, proxy, relay, settings, tools};
use crate::ui::widgets::{ant_button, ant_tag_with_icon, strong, BtnKind, BtnSize};
use crate::utils::now_ms;
use crate::IS_QUITTING;
use egui::{Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Shadow, Stroke, Vec2};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

static APP_LOGO_PNG: &[u8] = include_bytes!("../../resources/icons/kiro-logo.png");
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

struct SnapshotRunner {
    dir: std::path::PathBuf,
    routes: Vec<AppRoute>,
    index: usize,
    theme_override: Option<String>,
    phase_started: Instant,
    waiting_capture: bool,
    captured_flag: Arc<AtomicBool>,
}

impl SnapshotRunner {
    fn from_env() -> Option<Self> {
        let dir_raw = std::env::var("KIRO_LITE_SNAPSHOT_DIR").ok()?;
        let dir_trim = dir_raw.trim();
        if dir_trim.is_empty() {
            return None;
        }
        let dir = std::path::PathBuf::from(dir_trim);
        let _ = std::fs::create_dir_all(&dir);

        let all_routes = vec![
            AppRoute::Home,
            AppRoute::Accounts,
            AppRoute::Keys,
            AppRoute::Proxy,
            AppRoute::Relay,
            AppRoute::Tools,
            AppRoute::Logs,
            AppRoute::Settings,
            AppRoute::About,
        ];
        let routes = match std::env::var("KIRO_LITE_SNAPSHOT_ROUTES") {
            Ok(raw) if !raw.trim().is_empty() => {
                let parsed: Vec<AppRoute> = raw
                    .split(',')
                    .filter_map(|s| AppRoute::from_name(s.trim()))
                    .collect();
                if parsed.is_empty() {
                    all_routes
                } else {
                    parsed
                }
            }
            _ => all_routes,
        };

        let theme_override = std::env::var("KIRO_LITE_SNAPSHOT_THEME")
            .ok()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s == "light" || s == "dark");

        Some(Self {
            dir,
            routes,
            index: 0,
            theme_override,
            phase_started: Instant::now(),
            waiting_capture: false,
            captured_flag: Arc::new(AtomicBool::new(false)),
        })
    }
}

pub struct KiroApp {
    pub route: AppRoute,
    prev_route: AppRoute,
    gateway_menu_open: bool,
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
    snapshot: Option<SnapshotRunner>,

    pub home: home::HomeViewState,
    pub accounts: accounts::AccountsViewState,
    pub keys: keys::KeysViewState,
    pub proxy: proxy::ProxyViewState,
    pub relay: relay::RelayViewState,
    pub tools: tools::ToolsViewState,
    pub logs: logs::LogsViewState,
    pub settings_view: settings::SettingsViewState,
    pub about: about::AboutViewState,

    pub account_modals: account_modals::AccountModalsState,
    pub key_modals: key_modals::KeyModalsState,
    pub proxy_modals: proxy_modals::ProxyModalsState,
    pub relay_modals: relay_modals::RelayModalsState,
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

        let mut settings = get_settings();
        let mut snapshot = SnapshotRunner::from_env();
        if let Some(ref snap) = snapshot {
            if let Some(ref theme_ov) = snap.theme_override {
                settings.theme_mode = theme_ov.clone();
            }
        }
        let palette = apply_theme(ctx, &settings);

        let logo_tex = image::load_from_memory(APP_LOGO_PNG).ok().map(|img| {
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let color_image = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            ctx.load_texture("kiro_brand_logo", color_image, egui::TextureOptions::LINEAR)
        });

        let mut global_modals = global_modals::GlobalModalsState::default();
        if snapshot.is_none() && !STARTUP_UPDATE_CHECKED.swap(true, Ordering::SeqCst) {
            global_modals.start_startup_update_check();
        }
        ctx.request_repaint_after(Duration::from_secs(6));
        let now = Instant::now();
        let initial_route = snapshot
            .as_mut()
            .and_then(|s| s.routes.first().copied())
            .unwrap_or_else(load_last_route);

        Self {
            route: initial_route,
            prev_route: initial_route,
            gateway_menu_open: matches!(initial_route, AppRoute::Proxy | AppRoute::Relay),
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
            snapshot,
            home: home::HomeViewState::default(),
            accounts: accounts::AccountsViewState::default(),
            keys: keys::KeysViewState::default(),
            proxy: proxy::ProxyViewState::default(),
            relay: relay::RelayViewState::new(),
            tools: tools::ToolsViewState::default(),
            logs: logs::LogsViewState::default(),
            settings_view: settings::SettingsViewState::default(),
            about: about::AboutViewState::default(),
            account_modals: account_modals::AccountModalsState::default(),
            key_modals: key_modals::KeyModalsState::default(),
            proxy_modals: proxy_modals::ProxyModalsState::default(),
            relay_modals: relay_modals::RelayModalsState::new(),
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
                    toast("info", t("app.trayNoActive"));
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
                            toast("success", t("app.trayRefreshed"));
                        }
                        Err(e) => {
                            toast("error", format!("{}: {}", t("app.refreshFailed"), e.message));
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
                    toast("info", t("app.trayNoUsable"));
                    return;
                }
                let cur_idx = usable.iter().position(|a| a.is_active);
                let next_idx = cur_idx.map(|i| (i + 1) % usable.len()).unwrap_or(0);
                let next = usable[next_idx].clone();
                if next.is_active {
                    toast("info", t("app.trayNoOther"));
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
                                t_fmt("app.traySwitched", &[("email", &next.email)]),
                            );
                        }
                        Err(e) => {
                            toast("error", format!("{}: {}", t("app.switchFailed"), e.message));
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
                    if let Some(theme_ov) = self
                        .snapshot
                        .as_ref()
                        .and_then(|s| s.theme_override.as_ref())
                    {
                        self.settings.theme_mode = theme_ov.clone();
                    }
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
                UiAction::OpenRelayModal(req) => {
                    self.relay_modals.open(req);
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
            AppRoute::Proxy | AppRoute::Relay => Icon::CloudServer,
            AppRoute::Tools => Icon::Wrench,
            AppRoute::Logs => Icon::FileText,
            AppRoute::Settings => Icon::Settings,
            AppRoute::About => Icon::Info,
        }
    }

    fn is_gateway_route(route: AppRoute) -> bool {
        matches!(route, AppRoute::Proxy | AppRoute::Relay)
    }

    fn render_sidebar_nav_child(
        &self,
        ui: &mut egui::Ui,
        label: &str,
        active: bool,
    ) -> egui::Response {
        let row_h = 38.0;
        let w = ui.available_width();
        let (outer_rect, resp) = ui.allocate_exact_size(Vec2::new(w, row_h), egui::Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if ui.is_rect_visible(outer_rect) {
            let p = ui.painter();
            let rect = outer_rect.shrink2(egui::vec2(8.0, 0.0));
            let hovered = resp.hovered();
            if active {
                p.rect_filled(rect, CornerRadius::same(8), self.palette.primary_bg);
            } else if hovered {
                p.rect_filled(rect, CornerRadius::same(8), self.palette.fill_hover);
            }
            let fg = if active {
                self.palette.primary
            } else {
                self.palette.text_primary
            };
            let font = if active {
                egui::FontId::new(14.0, egui::FontFamily::Name("bold".into()))
            } else {
                egui::FontId::proportional(14.0)
            };
            let galley = p.layout_no_wrap(label.to_string(), font, fg);
            p.galley(
                egui::pos2(outer_rect.min.x + 46.0, rect.center().y - galley.size().y * 0.5),
                galley,
                fg,
            );
        }
        resp
    }

    fn render_sidebar_group_header(
        &self,
        ui: &mut egui::Ui,
        collapsed: bool,
        icon: Icon,
        label: &str,
        child_active: bool,
        expanded: bool,
    ) -> egui::Response {
        let row_h = 40.0;
        let w = ui.available_width();
        let (outer_rect, resp) = ui.allocate_exact_size(Vec2::new(w, row_h), egui::Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if ui.is_rect_visible(outer_rect) {
            let p = ui.painter();
            let rect = outer_rect.shrink2(egui::vec2(8.0, 0.0));
            let hovered = resp.hovered();
            if collapsed && child_active {
                p.rect_filled(rect, CornerRadius::same(8), self.palette.primary_bg);
            } else if hovered {
                p.rect_filled(rect, CornerRadius::same(8), self.palette.fill_hover);
            }
            let fg = if child_active {
                self.palette.primary
            } else {
                self.palette.text_primary
            };
            let icon_fg = if child_active {
                self.palette.primary
            } else if hovered {
                self.palette.text_primary
            } else {
                self.palette.text_secondary
            };
            let icon_sz = 15.0;
            if collapsed {
                let ir = egui::Rect::from_center_size(rect.center(), Vec2::splat(icon_sz));
                paint_icon(p, ir, icon, icon_fg);
            } else {
                let ir = egui::Rect::from_center_size(
                    egui::pos2(outer_rect.min.x + 28.0, rect.center().y),
                    Vec2::splat(icon_sz),
                );
                paint_icon(p, ir, icon, icon_fg);
                let font = if child_active {
                    egui::FontId::new(14.0, egui::FontFamily::Name("bold".into()))
                } else {
                    egui::FontId::proportional(14.0)
                };
                let galley = p.layout_no_wrap(label.to_string(), font, fg);
                p.galley(
                    egui::pos2(outer_rect.min.x + 46.0, rect.center().y - galley.size().y * 0.5),
                    galley,
                    fg,
                );
                let chev_icon = if expanded {
                    Icon::ChevronUp
                } else {
                    Icon::ChevronDown
                };
                let chev_rect = egui::Rect::from_center_size(
                    egui::pos2(rect.max.x - 16.0, rect.center().y),
                    Vec2::splat(11.0),
                );
                paint_icon(p, chev_rect, chev_icon, icon_fg);
            }
        }
        if collapsed {
            resp.clone().on_hover_text(label)
        } else {
            resp
        }
    }

    fn render_sidebar_nav_item(
        &self,
        ui: &mut egui::Ui,
        collapsed: bool,
        icon: Icon,
        label: &str,
        active: bool,
    ) -> egui::Response {
        let row_h = 40.0;
        let w = ui.available_width();
        let (outer_rect, resp) = ui.allocate_exact_size(Vec2::new(w, row_h), egui::Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if ui.is_rect_visible(outer_rect) {
            let p = ui.painter();
            let rect = outer_rect.shrink2(egui::vec2(8.0, 0.0));
            let hovered = resp.hovered();
            if active {
                p.rect_filled(rect, CornerRadius::same(8), self.palette.primary_bg);
            } else if hovered {
                p.rect_filled(rect, CornerRadius::same(8), self.palette.fill_hover);
            }

            let fg = if active {
                self.palette.primary
            } else {
                self.palette.text_primary
            };
            let icon_fg = if active {
                self.palette.primary
            } else if hovered {
                self.palette.text_primary
            } else {
                self.palette.text_secondary
            };

            let icon_sz = 15.0;
            if collapsed {
                let ir = egui::Rect::from_center_size(rect.center(), Vec2::splat(icon_sz));
                paint_icon(p, ir, icon, icon_fg);
            } else {
                let ir = egui::Rect::from_center_size(
                    egui::pos2(outer_rect.min.x + 28.0, rect.center().y),
                    Vec2::splat(icon_sz),
                );
                paint_icon(p, ir, icon, icon_fg);
                let font = if active {
                    egui::FontId::new(14.0, egui::FontFamily::Name("bold".into()))
                } else {
                    egui::FontId::proportional(14.0)
                };
                let galley = p.layout_no_wrap(label.to_string(), font, fg);
                p.galley(
                    egui::pos2(outer_rect.min.x + 46.0, rect.center().y - galley.size().y * 0.5),
                    galley,
                    fg,
                );
            }
        }
        if collapsed {
            resp.clone().on_hover_text(label)
        } else {
            resp
        }
    }

    fn render_sidebar_footer_btn(
        &self,
        ui: &mut egui::Ui,
        collapsed: bool,
        icon: Icon,
        icon_size: f32,
        label: &str,
        tooltip: &str,
    ) -> egui::Response {
        let h = 32.0;
        let w = if collapsed { 40.0 } else { ui.available_width() };
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), egui::Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            if resp.hovered() {
                p.rect_filled(rect, CornerRadius::same(8), self.palette.fill_hover);
            }
            let fg = self.palette.text_primary;
            if collapsed {
                let ir = egui::Rect::from_center_size(rect.center(), Vec2::splat(icon_size));
                paint_icon(p, ir, icon, fg);
            } else {
                // Footer sits inside a 10px margin, so +18px aligns with nav icon center (+28px total).
                let ir = egui::Rect::from_center_size(
                    egui::pos2(rect.min.x + 18.0, rect.center().y),
                    Vec2::splat(icon_size),
                );
                paint_icon(p, ir, icon, fg);
                let galley = p.layout_no_wrap(
                    label.to_string(),
                    egui::FontId::proportional(14.0),
                    fg,
                );
                p.galley(
                    egui::pos2(rect.min.x + 36.0, rect.center().y - galley.size().y * 0.5),
                    galley,
                    fg,
                );
            }
        }
        if tooltip.is_empty() {
            resp
        } else {
            resp.on_hover_text(tooltip)
        }
    }

    fn render_nav_sidebar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let collapsed = self.settings.sidebar_collapsed;
        let width = if collapsed { 80.0 } else { 228.0 };
        let panel_resp = egui::Panel::left("app_sidebar")
            .resizable(false)
            .show_separator_line(false)
            .exact_size(width)
            .frame(
                Frame::new()
                    .fill(self.palette.bg_sidebar)
                    .inner_margin(Margin::ZERO),
            )
            .show(ui, |ui| {
                let panel_rect = ui.max_rect();

                // 60px 品牌区：仅居中 34x34 Logo + 可选「新版本」红角标
                let (brand_rect, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 60.0), egui::Sense::hover());
                let logo_rect = egui::Rect::from_center_size(brand_rect.center(), Vec2::splat(34.0));
                if let Some(ref tex) = self.logo_tex {
                    let _ = ui.put(
                        logo_rect,
                        egui::Image::new(tex)
                            .fit_to_exact_size(Vec2::splat(34.0))
                            .corner_radius(CornerRadius::same(10)),
                    );
                }
                let logo_resp = ui
                    .interact(logo_rect, ui.scope_id().with("sidebar_logo"), egui::Sense::click())
                    .on_hover_text(t("app.backHome"));
                if logo_resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if logo_resp.clicked() {
                    self.route = AppRoute::Home;
                }

                if self.global_modals.has_update() {
                    let badge_txt = t("app.newVersionBadge");
                    let badge_font = egui::FontId::new(10.0, egui::FontFamily::Name("bold".into()));
                    let galley = ui.painter().layout_no_wrap(badge_txt, badge_font, Color32::WHITE);
                    let badge_w = (galley.size().x + 12.0).max(40.0);
                    let badge_rect = egui::Rect::from_min_size(
                        egui::pos2(logo_rect.max.x - 14.0, logo_rect.min.y - 7.0),
                        Vec2::new(badge_w, 18.0),
                    );
                    let p = ui.painter();
                    p.rect(
                        badge_rect,
                        CornerRadius::same(9),
                        Color32::from_rgb(0xff, 0x4d, 0x4f),
                        Stroke::new(2.0, self.palette.bg_sidebar),
                        egui::StrokeKind::Outside,
                    );
                    p.galley(
                        egui::pos2(
                            badge_rect.center().x - galley.size().x * 0.5,
                            badge_rect.center().y - galley.size().y * 0.5,
                        ),
                        galley,
                        Color32::WHITE,
                    );
                    let badge_resp = ui.interact(
                        badge_rect,
                        ui.scope_id().with("sidebar_update_badge"),
                        egui::Sense::click(),
                    );
                    if badge_resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if badge_resp.clicked() {
                        self.global_modals.open_update();
                    }
                }

                let account_count = get_account_data_arc()
                    .accounts
                    .iter()
                    .filter(|a| !is_account_trashed(a))
                    .count();
                let key_count = crate::gateway::service::load_keys().keys.len();

                let top_items = [
                    (AppRoute::Home, t("app.navHome")),
                    (
                        AppRoute::Accounts,
                        if account_count > 0 {
                            t_fmt("app.navAccountsCount", &[("count", &account_count.to_string())])
                        } else {
                            t("app.navAccounts")
                        },
                    ),
                    (
                        AppRoute::Keys,
                        if key_count > 0 {
                            t_fmt("app.navKeysCount", &[("count", &key_count.to_string())])
                        } else {
                            t("app.navKeys")
                        },
                    ),
                ];

                ui.spacing_mut().item_spacing.y = 4.0;
                for (route, label) in top_items {
                    let active = self.route == route;
                    if self
                        .render_sidebar_nav_item(
                            ui,
                            collapsed,
                            Self::route_icon(route),
                            &label,
                            active,
                        )
                        .clicked()
                    {
                        self.route = route;
                    }
                }

                // 「大模型网关」分组：含「本地反代」与「API反代」
                let gw_label = t("app.navProxy");
                let gw_local_label = t("app.navProxyLocal");
                let gw_relay_label = t("app.navProxyRelay");
                let gw_active = Self::is_gateway_route(self.route);
                let gw_resp = self.render_sidebar_group_header(
                    ui,
                    collapsed,
                    Icon::CloudServer,
                    &gw_label,
                    gw_active,
                    self.gateway_menu_open,
                );
                if collapsed {
                    egui::Popup::menu(&gw_resp)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| {
                            ui.set_min_width(136.0);
                            if ui
                                .selectable_label(self.route == AppRoute::Proxy, &gw_local_label)
                                .clicked()
                            {
                                self.route = AppRoute::Proxy;
                                ui.close();
                            }
                            if ui
                                .selectable_label(self.route == AppRoute::Relay, &gw_relay_label)
                                .clicked()
                            {
                                self.route = AppRoute::Relay;
                                ui.close();
                            }
                        });
                } else {
                    if gw_resp.clicked() {
                        self.gateway_menu_open = !self.gateway_menu_open;
                    }
                    if self.gateway_menu_open {
                        if self
                            .render_sidebar_nav_child(
                                ui,
                                &gw_local_label,
                                self.route == AppRoute::Proxy,
                            )
                            .clicked()
                        {
                            self.route = AppRoute::Proxy;
                        }
                        if self
                            .render_sidebar_nav_child(
                                ui,
                                &gw_relay_label,
                                self.route == AppRoute::Relay,
                            )
                            .clicked()
                        {
                            self.route = AppRoute::Relay;
                        }
                    }
                }

                let bottom_items = [
                    (AppRoute::Tools, t("app.navTools")),
                    (AppRoute::Logs, t("app.navLogs")),
                    (AppRoute::Settings, t("app.navSettings")),
                    (AppRoute::About, t("app.navAbout")),
                ];
                for (route, label) in bottom_items {
                    let active = self.route == route;
                    if self
                        .render_sidebar_nav_item(
                            ui,
                            collapsed,
                            Self::route_icon(route),
                            &label,
                            active,
                        )
                        .clicked()
                    {
                        self.route = route;
                    }
                }

                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    let footer_top_y = ui.max_rect().max.y - 90.0;
                    let _ = footer_top_y;
                    Frame::new()
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            let collapse_icon = if collapsed {
                                Icon::SidebarExpand
                            } else {
                                Icon::SidebarCollapse
                            };
                            let collapse_lbl = if collapsed {
                                t("app.sidebarExpand")
                            } else {
                                t("app.sidebarCollapse")
                            };
                            let collapse_resp = if collapsed {
                                ui.horizontal(|ui| {
                                    ui.add_space(((ui.available_width() - 40.0) * 0.5).max(0.0));
                                    self.render_sidebar_footer_btn(
                                        ui,
                                        true,
                                        collapse_icon,
                                        14.0,
                                        &collapse_lbl,
                                        &collapse_lbl,
                                    )
                                })
                                .inner
                            } else {
                                self.render_sidebar_footer_btn(
                                    ui,
                                    false,
                                    collapse_icon,
                                    14.0,
                                    &collapse_lbl,
                                    "",
                                )
                            };
                            if collapse_resp.clicked() {
                                self.settings =
                                    set_settings(json!({ "sidebarCollapsed": !collapsed }));
                            }

                            let is_dark = resolve_is_dark(ctx, &self.settings.theme_mode);
                            let (theme_icon, theme_lbl) = if is_dark {
                                (Icon::Sun, t("app.themeLightMode"))
                            } else {
                                (Icon::Moon, t("app.themeDarkMode"))
                            };
                            let theme_resp = if collapsed {
                                ui.horizontal(|ui| {
                                    ui.add_space(((ui.available_width() - 40.0) * 0.5).max(0.0));
                                    self.render_sidebar_footer_btn(
                                        ui, true, theme_icon, 16.0, &theme_lbl, &theme_lbl,
                                    )
                                })
                                .inner
                            } else {
                                self.render_sidebar_footer_btn(
                                    ui, false, theme_icon, 16.0, &theme_lbl, "",
                                )
                            };
                            if theme_resp.clicked() {
                                let next_mode = if is_dark { "light" } else { "dark" };
                                self.settings = set_settings(json!({ "themeMode": next_mode }));
                                self.sync_theme(ctx);
                            }
                        });
                    let top_y = ui.min_rect().min.y;
                    ui.painter().line_segment(
                        [
                            egui::pos2(panel_rect.min.x, top_y),
                            egui::pos2(panel_rect.max.x, top_y),
                        ],
                        Stroke::new(1.0, self.palette.border),
                    );
                });

                // 右侧 1px 分割线（画在 panel 内部避免溢出被裁切或露底）
                ui.painter().line_segment(
                    [
                        egui::pos2(panel_rect.max.x - 0.5, panel_rect.min.y),
                        egui::pos2(panel_rect.max.x - 0.5, panel_rect.max.y),
                    ],
                    Stroke::new(1.0, self.palette.border),
                );
            });
        let _ = panel_resp;
    }

    fn render_top_nav(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::Panel::top("app_topnav")
            .resizable(false)
            .show_separator_line(false)
            .exact_size(56.0)
            .frame(
                Frame::new()
                    .fill(self.palette.bg_sidebar)
                    .inner_margin(Margin::symmetric(16, 0)),
            )
            .show(ui, |ui| {
                let bar_rect = ui.max_rect();
                ui.horizontal_centered(|ui| {
                    let (logo_rect, logo_resp) =
                        ui.allocate_exact_size(Vec2::splat(32.0), egui::Sense::click());
                    if let Some(ref tex) = self.logo_tex {
                        let _ = ui.put(
                            logo_rect,
                            egui::Image::new(tex)
                                .fit_to_exact_size(Vec2::splat(32.0))
                                .corner_radius(CornerRadius::same(9)),
                        );
                    }
                    if logo_resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if logo_resp.on_hover_text(t("app.backHome")).clicked() {
                        self.route = AppRoute::Home;
                    }
                    if self.global_modals.has_update()
                        && ui
                            .add(
                                egui::Button::new(
                                    strong(t("app.newVersionBadge"), 10.0).color(Color32::WHITE),
                                )
                                .fill(Color32::from_rgb(0xff, 0x4d, 0x4f))
                                .corner_radius(CornerRadius::same(9)),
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

                    let before_gw = [
                        (AppRoute::Home, t("app.navHome")),
                        (
                            AppRoute::Accounts,
                            if account_count > 0 {
                                t_fmt("app.navAccountsCount", &[("count", &account_count.to_string())])
                            } else {
                                t("app.navAccounts")
                            },
                        ),
                        (
                            AppRoute::Keys,
                            if key_count > 0 {
                                t_fmt("app.navKeysCount", &[("count", &key_count.to_string())])
                            } else {
                                t("app.navKeys")
                            },
                        ),
                    ];

                    let after_gw = [
                        (AppRoute::Tools, t("app.navTools")),
                        (AppRoute::Logs, t("app.navLogs")),
                        (AppRoute::Settings, t("app.navSettings")),
                        (AppRoute::About, t("app.navAbout")),
                    ];

                    ui.add_space(16.0);
                    let render_top_item = |ui: &mut egui::Ui, label: String, active: bool| -> egui::Response {
                        let font = egui::FontId::proportional(14.0);
                        let fg = if active {
                            self.palette.primary
                        } else {
                            self.palette.text_primary
                        };
                        let measure = ui.painter().layout_no_wrap(label.clone(), font.clone(), fg);
                        let (item_r, resp) = ui.allocate_exact_size(
                            Vec2::new(measure.size().x + 20.0, 54.0),
                            egui::Sense::click(),
                        );
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if ui.is_rect_visible(item_r) {
                            let hovered = resp.hovered();
                            let draw_fg = if active {
                                self.palette.primary
                            } else if hovered {
                                self.palette.primary_hover
                            } else {
                                self.palette.text_primary
                            };
                            let galley = ui.painter().layout_no_wrap(label, font, draw_fg);
                            ui.painter().galley(
                                egui::pos2(
                                    item_r.center().x - galley.size().x * 0.5,
                                    item_r.center().y - galley.size().y * 0.5,
                                ),
                                galley,
                                draw_fg,
                            );
                            if active || hovered {
                                let line_col = if active {
                                    self.palette.primary
                                } else {
                                    self.palette.primary_hover
                                };
                                ui.painter().line_segment(
                                    [
                                        egui::pos2(item_r.min.x + 8.0, item_r.max.y - 1.0),
                                        egui::pos2(item_r.max.x - 8.0, item_r.max.y - 1.0),
                                    ],
                                    Stroke::new(2.0, line_col),
                                );
                            }
                        }
                        resp
                    };

                    for (route, label) in before_gw {
                        if render_top_item(ui, label, self.route == route).clicked() {
                            self.route = route;
                        }
                    }

                    let gw_label = t("app.navProxy");
                    let gw_local_label = t("app.navProxyLocal");
                    let gw_relay_label = t("app.navProxyRelay");
                    let gw_resp = render_top_item(ui, gw_label, Self::is_gateway_route(self.route));
                    egui::Popup::menu(&gw_resp)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| {
                            ui.set_min_width(136.0);
                            if ui
                                .selectable_label(self.route == AppRoute::Proxy, &gw_local_label)
                                .clicked()
                            {
                                self.route = AppRoute::Proxy;
                                ui.close();
                            }
                            if ui
                                .selectable_label(self.route == AppRoute::Relay, &gw_relay_label)
                                .clicked()
                            {
                                self.route = AppRoute::Relay;
                                ui.close();
                            }
                        });

                    for (route, label) in after_gw {
                        if render_top_item(ui, label, self.route == route).clicked() {
                            self.route = route;
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let is_dark = resolve_is_dark(ctx, &self.settings.theme_mode);
                        let (ic, tip) = if is_dark {
                            (Icon::Sun, t("app.themeLightMode"))
                        } else {
                            (Icon::Moon, t("app.themeDarkMode"))
                        };
                        if ant_button(ui, &self.palette, "", BtnKind::Text, BtnSize::Middle, Some(ic))
                            .on_hover_text(tip)
                            .clicked()
                        {
                            let next_mode = if is_dark { "light" } else { "dark" };
                            self.settings = set_settings(json!({ "themeMode": next_mode }));
                            self.sync_theme(ctx);
                        }
                    });
                });
                ui.painter().line_segment(
                    [
                        egui::pos2(bar_rect.min.x, bar_rect.max.y - 0.5),
                        egui::pos2(bar_rect.max.x, bar_rect.max.y - 0.5),
                    ],
                    Stroke::new(1.0, self.palette.border),
                );
            });
    }

    fn paint_titlebar_progress(&self, ui: &mut egui::Ui, pct: f32) {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(90.0, 6.0), egui::Sense::hover());
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            let r = CornerRadius::same(3);
            p.rect_filled(rect, r, self.palette.bar_off);
            let clamped = pct.clamp(0.0, 1.0);
            if clamped > 0.0 {
                let fw = (rect.width() * clamped).max(6.0);
                p.rect_filled(
                    egui::Rect::from_min_size(rect.min, Vec2::new(fw, rect.height())),
                    r,
                    self.palette.primary,
                );
            }
        }
    }

    fn render_titlebar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        self.home.poll_detect();
        let mut open_acc_detail: Option<String> = None;
        let mut trigger_acc_detect = false;
        let mut trigger_key_detect = false;

        egui::Panel::top("app_titlebar")
            .resizable(false)
            .show_separator_line(false)
            .exact_size(44.0)
            .frame(
                Frame::new()
                    .fill(self.palette.bg_body)
                    .inner_margin(Margin::symmetric(16, 0)),
            )
            .show(ui, |ui| {
                let bar_rect = ui.max_rect();
                ui.horizontal_centered(|ui| {
                    ui.label(strong(self.route.title(), 14.5).color(self.palette.text_primary));
                    ui.add_space(4.0);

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
                                .map(|u| format!("  {}", format_countdown(Some(u))))
                                .unwrap_or_default();
                            let pct = task.done as f32 / task.total.max(1) as f32;
                            let text = format!("{} {}/{}{throttle}", task.label, task.done, task.total);
                            let block = Frame::new()
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(6, 4))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        self.paint_titlebar_progress(ui, pct);
                                        ui.label(
                                            RichText::new(text)
                                                .size(12.0)
                                                .color(self.palette.text_muted),
                                        );
                                    });
                                });
                            if let Some(ref lid) = task.log_id {
                                let resp = ui
                                    .interact(
                                        block.response.rect,
                                        ui.scope_id().with(("title_task", lid)),
                                        egui::Sense::click(),
                                    )
                                    .on_hover_text(t("app.taskViewResult"));
                                if resp.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if resp.clicked() {
                                    actions.push(UiAction::OpenRefreshDetail {
                                        log_id: lid.clone(),
                                    });
                                }
                            }
                            if task.aborting {
                                ui.label(
                                    RichText::new(t("app.taskAborting"))
                                        .size(12.0)
                                        .color(self.palette.text_muted),
                                );
                            } else {
                                let stop_resp = ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(t("app.taskAbort"))
                                                .size(12.0)
                                                .color(self.palette.danger),
                                        )
                                        .frame(false),
                                    )
                                    .on_hover_text(t("app.abortRefreshTitle"));
                                if stop_resp.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if stop_resp.clicked() {
                                    crate::accounts::scheduler::cancel_task(lane);
                                }
                            }
                        }
                    }

                    let key_sched = crate::gateway::scheduler::scheduler_snapshot();
                    if key_sched.running {
                        let throttle = key_sched
                            .throttle_until
                            .map(|u| format!("  {}", format_countdown(Some(u))))
                            .unwrap_or_default();
                        let pct = key_sched.done as f32 / key_sched.total.max(1) as f32;
                        let text = format!(
                            "{} {}/{}{throttle}",
                            t("app.taskApiKeyUsageRefresh"),
                            key_sched.done,
                            key_sched.total
                        );
                        let block = Frame::new()
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(6, 4))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    self.paint_titlebar_progress(ui, pct);
                                    ui.label(
                                        RichText::new(text)
                                            .size(12.0)
                                            .color(self.palette.text_muted),
                                    );
                                });
                            });
                        if let Some(ref lid) = key_sched.log_id {
                            let resp = ui
                                .interact(
                                    block.response.rect,
                                    ui.scope_id().with(("title_key_task", lid)),
                                    egui::Sense::click(),
                                )
                                .on_hover_text(t("app.taskViewResult"));
                            if resp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if resp.clicked() {
                                actions.push(UiAction::OpenRefreshDetail {
                                    log_id: lid.clone(),
                                });
                            }
                        }
                        if key_sched.aborting {
                            ui.label(
                                RichText::new(t("app.taskAborting"))
                                    .size(12.0)
                                    .color(self.palette.text_muted),
                            );
                        } else {
                            let stop_resp = ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(t("app.taskAbort"))
                                            .size(12.0)
                                            .color(self.palette.danger),
                                    )
                                    .frame(false),
                                )
                                .on_hover_text(t("app.abortKeyRefreshTitle"));
                            if stop_resp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if stop_resp.clicked() {
                                crate::gateway::scheduler::cancel_sync();
                            }
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if self.route == AppRoute::Accounts {
                            let detecting = self.home.is_detecting();
                            let btn_lbl = if detecting {
                                tr("app.detecting", "检测中…")
                            } else {
                                t("app.redetect")
                            };
                            if ui
                                .add_enabled_ui(!detecting, |ui| {
                                    ant_button(
                                        ui,
                                        &self.palette,
                                        &btn_lbl,
                                        BtnKind::Default,
                                        BtnSize::Small,
                                        Some(Icon::Refresh),
                                    )
                                })
                                .inner
                                .clicked()
                            {
                                trigger_acc_detect = true;
                            }

                            let data = get_account_data_arc();
                            let privacy_email = self.settings.privacy_mode
                                && self
                                    .settings
                                    .account_privacy_fields
                                    .iter()
                                    .any(|f| f == "email");
                            if let Some(cli_active) =
                                data.accounts.iter().find(|a| a.is_active_cli == Some(true))
                            {
                                let label = display_email(&cli_active.email, privacy_email);
                                let resp = ant_tag_with_icon(
                                    ui,
                                    &self.palette,
                                    &t_fmt("app.cliAccount", &[("account", &label)]),
                                    TagColor::Processing,
                                    Some(Icon::CheckCircleFilled),
                                    None,
                                )
                                .on_hover_text(t("app.viewAccountDetail"));
                                if resp.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if resp.clicked() {
                                    open_acc_detail = Some(cli_active.id.clone());
                                }
                            } else {
                                let _ = ant_tag_with_icon(
                                    ui,
                                    &self.palette,
                                    &t("app.cliNoMatch"),
                                    TagColor::Default,
                                    Some(Icon::Info),
                                    None,
                                );
                            }
                            if let Some(active) = data.accounts.iter().find(|a| a.is_active) {
                                let label = display_email(&active.email, privacy_email);
                                let resp = ant_tag_with_icon(
                                    ui,
                                    &self.palette,
                                    &t_fmt("app.ideAccount", &[("account", &label)]),
                                    TagColor::Success,
                                    Some(Icon::CheckCircleFilled),
                                    None,
                                )
                                .on_hover_text(t("app.viewAccountDetail"));
                                if resp.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if resp.clicked() {
                                    open_acc_detail = Some(active.id.clone());
                                }
                            } else {
                                let _ = ant_tag_with_icon(
                                    ui,
                                    &self.palette,
                                    &t("app.ideNoMatch"),
                                    TagColor::Default,
                                    Some(Icon::Info),
                                    None,
                                );
                            }
                        } else if self.route == AppRoute::Keys {
                            let detecting = self.keys.is_detecting_gateway();
                            let btn_lbl = if detecting {
                                tr("app.detecting", "检测中…")
                            } else {
                                t("app.redetect")
                            };
                            if ui
                                .add_enabled_ui(!detecting, |ui| {
                                    ant_button(
                                        ui,
                                        &self.palette,
                                        &btn_lbl,
                                        BtnKind::Default,
                                        BtnSize::Small,
                                        Some(Icon::Refresh),
                                    )
                                })
                                .inner
                                .clicked()
                            {
                                trigger_key_detect = true;
                            }

                            let key_data = crate::gateway::service::load_keys();
                            let mask_key = self.settings.privacy_mode
                                && self.settings.key_privacy_fields.iter().any(|f| f == "apiKey");
                            let mask_note = self.settings.privacy_mode
                                && self.settings.key_privacy_fields.iter().any(|f| f == "note");
                            if let Some(active) = key_data
                                .active_key_id
                                .as_deref()
                                .filter(|_| key_data.enabled)
                                .and_then(|id| key_data.keys.iter().find(|k| k.id == id))
                            {
                                let k = display_key(&active.key, mask_key);
                                let n = display_note(active.note.as_deref(), mask_note);
                                let txt = if n.is_empty() { k } else { format!("{n} · {k}") };
                                let _ = ant_tag_with_icon(
                                    ui,
                                    &self.palette,
                                    &t_fmt("app.currentApiKey", &[("key", &txt)]),
                                    TagColor::Success,
                                    Some(Icon::CheckCircleFilled),
                                    None,
                                );
                            } else if key_data.enabled {
                                let _ = ant_tag_with_icon(
                                    ui,
                                    &self.palette,
                                    &t("app.gatewayNoKey"),
                                    TagColor::Warning,
                                    Some(Icon::ExclamationCircleFilled),
                                    None,
                                );
                            } else {
                                let _ = ant_tag_with_icon(
                                    ui,
                                    &self.palette,
                                    &t("app.gatewayOff"),
                                    TagColor::Default,
                                    Some(Icon::Info),
                                    None,
                                );
                            }
                        }
                    });
                });
                ui.painter().line_segment(
                    [
                        egui::pos2(bar_rect.min.x, bar_rect.max.y - 0.5),
                        egui::pos2(bar_rect.max.x, bar_rect.max.y - 0.5),
                    ],
                    Stroke::new(1.0, self.palette.border),
                );
            });

        if trigger_acc_detect {
            self.home.trigger_detect(true);
        }
        if trigger_key_detect {
            self.keys.trigger_detect_gateway();
        }
        if let Some(acc_id) = open_acc_detail {
            self.accounts.actions.open_detail(acc_id);
        }
    }

    fn render_toasts(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.toasts.retain(|t| t.expires_at > now);
        if self.toasts.is_empty() {
            return;
        }
        let shadow = Shadow {
            offset: [0, 6],
            blur: 16,
            spread: 0,
            color: self.palette.shadow_color,
        };
        egui::Area::new(egui::Id::NULL.with("kal_toasts"))
            .anchor(egui::Align2::CENTER_TOP, Vec2::new(0.0, 16.0))
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    for toast_item in self.toasts.iter().rev().take(4) {
                        let (icon, color) = match toast_item.level.as_str() {
                            "success" => (Icon::CheckCircleFilled, self.palette.success),
                            "error" => (Icon::ExclamationCircleFilled, self.palette.danger),
                            "warn" | "warning" => (Icon::ExclamationCircleFilled, self.palette.warning),
                            _ => (Icon::InfoCircleFilled, self.palette.info),
                        };
                        Frame::new()
                            .fill(self.palette.bg_card)
                            .stroke(Stroke::new(1.0, self.palette.border))
                            .corner_radius(CornerRadius::same(8))
                            .shadow(shadow)
                            .inner_margin(Margin::symmetric(14, 9))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    draw_icon(ui, icon, 16.0, color);
                                    ui.label(
                                        RichText::new(&toast_item.message)
                                            .size(14.0)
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
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.palette.bg_body.to_normalized_gamma_f32()
    }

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

        if self.snapshot.is_none()
            && ctx.input(|i| i.viewport().close_requested())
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
        let mut lang_dirty = false;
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
                AppEvent::LanguageChanged(_) => {
                    lang_dirty = true;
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
            self.relay.on_event(&ev);
            self.tools.on_event(&ev);
            self.logs.on_event(&ev);
            self.settings_view.on_event(&ev);
            self.about.on_event(&ev);
            self.account_modals.on_event(&ev);
            self.key_modals.on_event(&ev);
            self.proxy_modals.on_event(&ev);
            self.global_modals.on_event(&ev);
        }

        if lang_dirty {
            menu::rebuild_app_menu_main_thread();
            tray::rebuild_tray_main_thread();
            ctx.request_repaint();
        } else if tray_dirty {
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

        if let Some(ref mut snap) = self.snapshot {
            ctx.request_repaint();
            if snap.waiting_capture {
                if snap.captured_flag.load(Ordering::SeqCst) {
                    snap.waiting_capture = false;
                    snap.captured_flag.store(false, Ordering::SeqCst);
                    snap.index += 1;
                    if snap.index >= snap.routes.len() {
                        IS_QUITTING.store(true, Ordering::SeqCst);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    } else {
                        self.route = snap.routes[snap.index];
                        snap.phase_started = Instant::now();
                    }
                }
            } else if snap.index < snap.routes.len() {
                self.route = snap.routes[snap.index];
                if snap.phase_started.elapsed() >= Duration::from_millis(2500) {
                    snap.waiting_capture = true;
                    snap.captured_flag.store(false, Ordering::SeqCst);
                    let theme_label = if self.palette.is_dark { "dark" } else { "light" };
                    let out_path = snap.dir.join(format!(
                        "{}-{}.png",
                        snap.routes[snap.index].as_name(),
                        theme_label
                    ));
                    let flag = Arc::clone(&snap.captured_flag);
                    let repaint_ctx = ctx.clone();
                    ctx.request_screenshot(move |img: Arc<egui::ColorImage>| {
                        let w = img.width() as u32;
                        let h = img.height() as u32;
                        if w > 0 && h > 0 {
                            if let Err(e) = image::save_buffer(
                                &out_path,
                                img.as_raw(),
                                w,
                                h,
                                image::ColorType::Rgba8,
                            ) {
                                eprintln!(
                                    "[Snapshot] failed to save {}: {e}",
                                    out_path.display()
                                );
                            }
                        }
                        flag.store(true, Ordering::SeqCst);
                        repaint_ctx.request_repaint();
                    });
                }
            }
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
                    .inner_margin(Margin {
                        left: 24,
                        right: 24,
                        top: 20,
                        bottom: 28,
                    }),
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
                        AppRoute::Relay => self.relay.show(ui, &mut shared),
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
            self.relay_modals.show(&ctx, &mut shared);
            self.global_modals.show(&ctx, &mut shared);
        }

        self.process_actions(&ctx, actions);
        if self.route != self.prev_route {
            if Self::is_gateway_route(self.route) && !Self::is_gateway_route(self.prev_route) {
                self.gateway_menu_open = true;
            }
            self.prev_route = self.route;
        }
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
