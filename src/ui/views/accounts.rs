// 账户管理视图 + 共享详情抽屉 / 切号结果弹窗 / CLI 工具检测弹窗
use crate::accounts::proactive_renewal::{clear_proactive_renewal, schedule_for_active_account};
use crate::accounts::scheduler::{
    cancel_task, mark_manual_full_refresh, oldest_checked_first, run_batch_operation,
    scheduler_snapshot, should_skip_usage_refresh, AccountLane, AccountSchedulerSnapshot, BatchKind,
};
use crate::accounts::usage_history::{append_usage_point, get_recent_usage, RecentUsage};
use crate::accounts::{
    check_account_status, forget_switched_accounts, login_account_to_cli, refresh_account_token,
    set_last_switched_account_id, switch_account,
};
use crate::desktop::browser::open_url;
use crate::desktop::portal::open_account_portal;
use crate::events::{emit, toast, AppEvent};
use crate::export::reveal_exported;
use crate::i18n::{tr, tr_fmt};
use crate::kiro::auth::clear_kiro_sso_cache;
use crate::kiro::cli_auth::logout_kiro_cli;
use crate::kiro::process::restart_kiro_ide;
use crate::kiro::tools_install::detect_kiro_tools;
use crate::runtime::spawn;
use crate::store::{
    delete_account_data, get_account_data, get_account_data_arc, get_settings, set_account_data,
    set_settings,
};
use crate::types::{
    group_ids_of_account, is_account_trashed, Account, AccountGroup, AccountStoreData, AppSettings,
    KiroCliLoginInput, KiroCliLoginResult, KiroToolsInstallInfo, RestartIdeResult,
    SwitchAccountInput, SwitchAccountResult,
};
use crate::ui::helpers::{
    copy_to_clipboard, display_email, display_note, format_checked_at, format_credits,
    format_credits_pair, format_date, format_full_datetime, idp_badge, mask_nickname,
    status_badge, subscription_badge, token_life_label, usage_color,
};
use crate::ui::icons::{paint_icon, Icon};
use crate::ui::theme::{TagColor, ThemePalette};
use crate::ui::transfer::{build_export_content, default_export_fields, ExportFormat};
use crate::ui::views::context::{AccountModalRequest, UiAction, UiShared};
use crate::ui::widgets::{
    ant_button, ant_checkbox, ant_checkbox_indeterminate, ant_percent_text,
    ant_privacy_button_group, ant_search_scope_input, ant_segmented_bar, ant_select_btn,
    ant_switch_sized, ant_tag, ant_tag_borderless_icon, ant_tag_width, ant_vertical_divider,
    chip_toggle, hover_shadow, modal_window, quota_bar, section_card, side_drawer, strong,
    BtnKind, BtnSize,
};
use crate::utils::now_ms;
use chrono::{Local, NaiveDate, TimeZone};
use egui::{
    Align, Color32, CornerRadius, FontId, Frame, Layout, Margin, Rect, RichText, Sense, Shadow,
    Stroke, Vec2,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KiroToolsMode {
    Cli,
    All,
}

#[derive(Default)]
struct AccountsBridge {
    reset_filter: bool,
    pending_batch_query: Option<Vec<String>>,
    pending_tools_check: Option<(Option<String>, KiroToolsMode)>,
}

fn bridge() -> &'static Mutex<AccountsBridge> {
    static BRIDGE: OnceLock<Mutex<AccountsBridge>> = OnceLock::new();
    BRIDGE.get_or_init(|| Mutex::new(AccountsBridge::default()))
}

pub fn request_filter_reset() {
    if let Ok(mut b) = bridge().lock() {
        b.reset_filter = true;
    }
}

pub fn set_pending_batch_query(queries: Vec<String>) {
    if let Ok(mut b) = bridge().lock() {
        b.pending_batch_query = Some(queries);
    }
    crate::events::repaint();
}

pub(crate) fn request_open_kiro_tools_check(account_id: Option<String>, mode: KiroToolsMode) {
    if let Ok(mut b) = bridge().lock() {
        b.pending_tools_check = Some((account_id, mode));
    }
    crate::events::repaint();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchScope {
    #[default]
    All,
    Email,
    Nickname,
    Note,
}

impl SearchScope {
    fn label(self) -> String {
        match self {
            Self::All => tr("accounts.searchSmart", "智能搜索"),
            Self::Email => tr("common.email", "邮箱"),
            Self::Nickname => tr("accounts.searchNickname", "昵称"),
            Self::Note => tr("common.note", "备注"),
        }
    }

    fn hint(self) -> String {
        match self {
            Self::All => tr("accounts.searchAllPlaceholder", "搜索邮箱 / 昵称 / 备注"),
            Self::Email => tr("accounts.searchEmailPlaceholder", "只搜邮箱"),
            Self::Nickname => tr("accounts.searchNicknamePlaceholder", "只搜昵称"),
            Self::Note => tr("accounts.searchNotePlaceholder", "只搜备注"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccountSortKey {
    #[default]
    CreatedAt,
    Email,
    Usage,
    UsedCredits,
    RemainingCredits,
    Recent30,
    Recent60,
    Reset,
    Token,
}

impl AccountSortKey {
    const ALL: &'static [Self] = &[
        Self::CreatedAt,
        Self::Email,
        Self::Usage,
        Self::UsedCredits,
        Self::RemainingCredits,
        Self::Recent30,
        Self::Recent60,
        Self::Reset,
        Self::Token,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::CreatedAt => "添加时间",
            Self::Email => "邮箱字母",
            Self::Usage => "用量占比",
            Self::UsedCredits => "使用积分",
            Self::RemainingCredits => "剩余积分",
            Self::Recent30 => "近半小时积分用量",
            Self::Recent60 => "近1小时积分用量",
            Self::Reset => "剩余重置天数",
            Self::Token => "Token 有效期",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortDir {
    Asc,
    #[default]
    Desc,
}

impl SortDir {
    fn toggle(&mut self) {
        *self = match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        };
    }

    fn dir_label(self) -> &'static str {
        match self {
            Self::Asc => "升序",
            Self::Desc => "降序",
        }
    }
}

#[derive(Default, Clone)]
pub struct AccountFilter {
    pub search: String,
    pub search_scope: SearchScope,
    pub queries: Vec<String>,
    pub statuses: Vec<String>,
    pub subscriptions: Vec<String>,
    pub idps: Vec<String>,
    pub token_states: Vec<String>,
    pub usage_min: String,
    pub usage_max: String,
    pub credit_min: String,
    pub credit_max: String,
    pub remaining_min: String,
    pub remaining_max: String,
    pub days_remaining_min: String,
    pub days_remaining_max: String,
    pub created_from: String,
    pub created_to: String,
    pub group_ids: Vec<String>,
    pub trash_view: bool,
}

impl AccountFilter {
    pub fn active_filter_count(&self) -> usize {
        let mut n = 0;
        if !self.statuses.is_empty() {
            n += self.statuses.len();
        }
        if !self.subscriptions.is_empty() {
            n += self.subscriptions.len();
        }
        if !self.idps.is_empty() {
            n += self.idps.len();
        }
        if !self.token_states.is_empty() {
            n += self.token_states.len();
        }
        if !self.usage_min.trim().is_empty() || !self.usage_max.trim().is_empty() {
            n += 1;
        }
        if !self.credit_min.trim().is_empty() || !self.credit_max.trim().is_empty() {
            n += 1;
        }
        if !self.remaining_min.trim().is_empty() || !self.remaining_max.trim().is_empty() {
            n += 1;
        }
        if !self.days_remaining_min.trim().is_empty() || !self.days_remaining_max.trim().is_empty()
        {
            n += 1;
        }
        if !self.created_from.trim().is_empty() || !self.created_to.trim().is_empty() {
            n += 1;
        }
        n
    }

    pub fn clear_advanced(&mut self) {
        self.statuses.clear();
        self.subscriptions.clear();
        self.idps.clear();
        self.token_states.clear();
        self.usage_min.clear();
        self.usage_max.clear();
        self.credit_min.clear();
        self.credit_max.clear();
        self.remaining_min.clear();
        self.remaining_max.clear();
        self.days_remaining_min.clear();
        self.days_remaining_max.clear();
        self.created_from.clear();
        self.created_to.clear();
    }

    pub fn has_any_criteria(&self) -> bool {
        !self.search.trim().is_empty()
            || !self.queries.is_empty()
            || !self.group_ids.is_empty()
            || self.active_filter_count() > 0
    }
}

pub(crate) fn privacy_enabled_for(settings: &AppSettings, field: &str) -> bool {
    if !settings.privacy_mode {
        return false;
    }
    if settings.account_privacy_fields.is_empty() {
        true
    } else {
        settings.account_privacy_fields.iter().any(|f| f == field)
    }
}

#[allow(dead_code)]
pub(crate) fn account_display_title(acc: &Account, settings: &AppSettings) -> String {
    let hide_email = privacy_enabled_for(settings, "email");
    let hide_nick = privacy_enabled_for(settings, "nickname");
    if let Some(nick) = acc.nickname.as_deref().filter(|s| !s.trim().is_empty()) {
        if hide_nick {
            mask_nickname(nick)
        } else {
            nick.to_string()
        }
    } else {
        display_email(&acc.email, hide_email)
    }
}

pub(crate) fn account_display_email(acc: &Account, settings: &AppSettings) -> String {
    display_email(&acc.email, privacy_enabled_for(settings, "email"))
}

pub(crate) fn account_display_note(acc: &Account, settings: &AppSettings) -> String {
    display_note(
        acc.note.as_deref(),
        privacy_enabled_for(settings, "note"),
    )
}

pub(crate) fn status_tag_color(status: &str) -> TagColor {
    match status {
        "active" => TagColor::Success,
        "expired" | "exhausted" => TagColor::Warning,
        "error" | "banned" => TagColor::Error,
        _ => TagColor::Default,
    }
}

pub(crate) fn sub_tag_color(sub_type: &str) -> TagColor {
    match sub_type {
        "Pro" => TagColor::Processing,
        "Pro_Plus" | "Pro_Max" => TagColor::Purple,
        "Power" => TagColor::Warning,
        "Teams" => TagColor::Cyan,
        "Student" => TagColor::Success,
        _ => TagColor::Default,
    }
}

pub(crate) fn idp_tag_color(idp: &str) -> TagColor {
    match idp {
        "BuilderId" => TagColor::Processing,
        "Github" => TagColor::Default,
        "Google" => TagColor::Error,
        "Enterprise" => TagColor::Warning,
        _ => TagColor::Default,
    }
}

fn format_date_str(s: Option<&str>) -> String {
    let Some(raw) = s.map(str::trim).filter(|v| !v.is_empty()) else {
        return "-".to_string();
    };
    if let Some(prefix) = raw.get(..10) {
        let bytes = prefix.as_bytes();
        if bytes.len() == 10 && bytes[4] == b'-' && bytes[7] == b'-' {
            return prefix.to_string();
        }
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(raw) {
        return dt.format("%Y-%m-%d").to_string();
    }
    raw.to_string()
}

fn format_percent_text(raw_pct: f64) -> String {
    let value = raw_pct.clamp(0.0, 100.0);
    if value <= 0.0 {
        "0".to_string()
    } else if value >= 100.0 {
        "100".to_string()
    } else {
        format!("{value:.2}")
    }
}

fn token_life_compact(expires_at: i64) -> (String, bool) {
    if expires_at <= 0 {
        return ("未知".to_string(), true);
    }
    let rem = expires_at - now_ms();
    if rem <= 0 {
        return ("已过期".to_string(), true);
    }
    let mins = ((rem as f64) / 60_000.0).round() as i64;
    if mins <= 0 {
        return ("已过期".to_string(), true);
    }
    if mins < 60 {
        (format!("{mins} 分钟"), mins < 10)
    } else {
        let hours = ((rem as f64) / 3_600_000.0).round() as i64;
        (format!("{hours} 小时"), false)
    }
}

fn soft_tag(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    text: &str,
    color: TagColor,
    trailing_icon: Option<Icon>,
    clickable: bool,
) -> egui::Response {
    ant_tag_borderless_icon(ui, p, text, color, None, trailing_icon, clickable)
}

fn compact_icon_btn(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    icon: Icon,
    tint: Option<Color32>,
    tooltip: &str,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(24.0), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if enabled && resp.hovered() {
            painter.rect_filled(rect, CornerRadius::same(6), p.fill_hover);
        }
        let col = if !enabled {
            p.text_disabled
        } else {
            tint.unwrap_or(p.text_secondary)
        };
        let ir = Rect::from_center_size(rect.center(), Vec2::splat(13.5));
        paint_icon(painter, ir, icon, col);
    }
    resp.on_hover_text(tooltip)
}

fn ant_alert(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    color: TagColor,
    title: &str,
    desc: Option<&str>,
) {
    let (bg, border, fg) = p.tag(color);
    let icon = match color {
        TagColor::Success => Icon::Check,
        TagColor::Warning | TagColor::Orange | TagColor::Error => Icon::AlertTriangle,
        _ => Icon::Info,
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
                paint_icon(ui.painter(), ir, icon, fg);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new(title).size(13.5).color(p.text_primary));
                    if let Some(d) = desc.filter(|s| !s.is_empty()) {
                        ui.label(RichText::new(d).size(12.0).color(p.text_secondary));
                    }
                });
            });
        });
}

fn ant_descriptions_row(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    label: &str,
    add_val: impl FnOnce(&mut egui::Ui),
) {
    Frame::new()
        .fill(p.bg_card)
        .stroke(Stroke::new(1.0, p.border_secondary))
        .corner_radius(CornerRadius::same(0))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(96.0, 0.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_width(96.0);
                        ui.label(RichText::new(label).size(12.5).color(p.text_muted));
                    },
                );
                ui.vertical(|ui| {
                    add_val(ui);
                });
            });
        });
}

pub(crate) fn is_expiring_sub(acc: &Account) -> bool {
    acc.subscription
        .days_remaining
        .is_some_and(|d| (0..=7).contains(&d))
        || acc.status == "expiring"
}

fn token_state_of(acc: &Account, now: i64) -> &'static str {
    let exp = acc.credentials.expires_at;
    if exp <= 0 || exp <= now {
        "expired"
    } else if exp - now <= 5 * 60 * 1000 {
        "expiring"
    } else {
        "valid"
    }
}

fn parse_bound(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        t.parse::<f64>().ok()
    }
}

fn parse_date_bound_ms(s: &str, end_of_day: bool) -> Option<i64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let date = NaiveDate::parse_from_str(t, "%Y-%m-%d").ok()?;
    let ndt = if end_of_day {
        date.and_hms_milli_opt(23, 59, 59, 999)?
    } else {
        date.and_hms_milli_opt(0, 0, 0, 0)?
    };
    Local
        .from_local_datetime(&ndt)
        .single()
        .map(|dt| dt.timestamp_millis())
}

fn next_reset_ms(acc: &Account) -> Option<i64> {
    acc.usage
        .next_reset_date
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp_millis())
}

pub(crate) fn build_switch_input(acc: &Account) -> SwitchAccountInput {
    SwitchAccountInput {
        account_id: acc.id.clone(),
        access_token: acc.credentials.access_token.clone(),
        refresh_token: acc.credentials.refresh_token.clone(),
        client_id: acc.credentials.client_id.clone(),
        client_secret: acc.credentials.client_secret.clone(),
        region: acc.credentials.region.clone(),
        start_url: acc.credentials.start_url.clone(),
        auth_method: acc.credentials.auth_method.clone(),
        provider: acc.credentials.provider.clone().or_else(|| Some(acc.idp.clone())),
        profile_arn: acc.profile_arn.clone().or_else(|| acc.credentials.profile_arn.clone()),
    }
}

pub(crate) fn build_cli_input(acc: &Account) -> KiroCliLoginInput {
    KiroCliLoginInput {
        account_id: acc.id.clone(),
        access_token: acc.credentials.access_token.clone(),
        refresh_token: acc.credentials.refresh_token.clone(),
        client_id: acc.credentials.client_id.clone(),
        client_secret: acc.credentials.client_secret.clone(),
        region: acc.credentials.region.clone(),
        start_url: acc.credentials.start_url.clone(),
        auth_method: acc.credentials.auth_method.clone(),
        provider: acc.credentials.provider.clone().or_else(|| Some(acc.idp.clone())),
        profile_arn: acc.profile_arn.clone().or_else(|| acc.credentials.profile_arn.clone()),
    }
}

pub(crate) fn toggle_vec_item(vec: &mut Vec<String>, item: &str) {
    if let Some(pos) = vec.iter().position(|x| x == item) {
        vec.remove(pos);
    } else {
        vec.push(item.to_string());
    }
}

fn copy_oidc_json(acc: &Account) {
    let settings = get_settings();
    let fields = default_export_fields();
    let content = build_export_content(
        ExportFormat::Oidc,
        std::slice::from_ref(acc),
        true,
        env!("CARGO_PKG_VERSION"),
        &[],
        &fields,
    );
    let _ = settings;
    match copy_to_clipboard(&content) {
        Ok(()) => toast("success", format!("已复制 {} 的 OIDC JSON", acc.email)),
        Err(e) => toast("error", format!("复制失败: {e}")),
    }
}

// ============ 共享详情抽屉 / 切号结果弹窗 / Kiro CLI 检测弹窗 ============

#[derive(Clone)]
pub(crate) struct SwitchModalState {
    #[allow(dead_code)]
    pub account_id: String,
    pub email: String,
    #[allow(dead_code)]
    pub provider: String,
    pub ide_result: Option<SwitchAccountResult>,
    pub cli_result: Option<KiroCliLoginResult>,
    pub ide_error: Option<String>,
    pub cli_error: Option<String>,
    pub restarting_ide: bool,
    pub restart_msg: Option<(bool, String)>,
}

pub(crate) struct KiroToolsModalState {
    pub account_id: Option<String>,
    pub mode: KiroToolsMode,
    pub loading: bool,
    pub info: Option<KiroToolsInstallInfo>,
    pub skip_crew: bool,
    pub running_login: bool,
}

#[derive(Clone)]
pub(crate) enum ConfirmAction {
    LogoutIde,
    LogoutCli,
    DeleteSingle { id: String, permanent: bool },
    DeleteBatch { ids: Vec<String>, permanent: bool },
}

pub(crate) enum AccountOpOutcome {
    FinishedBusy(String),
    SwitchDone {
        account_id: String,
        email: String,
        provider: String,
        ide_res: Result<SwitchAccountResult, String>,
    },
    CliDone {
        account_id: String,
        email: String,
        provider: String,
        cli_res: Result<KiroCliLoginResult, String>,
    },
    AllDone {
        account_id: String,
        email: String,
        provider: String,
        ide_res: Result<SwitchAccountResult, String>,
        cli_res: Result<KiroCliLoginResult, String>,
    },
    ToolsDetected(KiroToolsInstallInfo),
    IdeRestarted(RestartIdeResult),
}

#[derive(Default)]
pub(crate) struct AccountLoginDrawerState {
    pub detail_account_id: Option<String>,
    pub drawer_open: bool,
    pub reveal_secrets: bool,
    pub busy_ids: HashSet<String>,
    pub switch_modal: Option<SwitchModalState>,
    pub tools_modal: Option<KiroToolsModalState>,
    pub confirm_action: Option<ConfirmAction>,
    async_outcomes: Arc<Mutex<Vec<AccountOpOutcome>>>,
}

impl AccountLoginDrawerState {
    pub fn open_detail(&mut self, account_id: String) {
        self.detail_account_id = Some(account_id);
        self.drawer_open = true;
        self.reveal_secrets = false;
    }

    pub fn open_tools_check(&mut self, account_id: Option<String>, mode: KiroToolsMode) {
        self.tools_modal = Some(KiroToolsModalState {
            account_id,
            mode,
            loading: true,
            info: None,
            skip_crew: false,
            running_login: false,
        });
        self.detect_tools(false);
    }

    fn detect_tools(&self, fresh: bool) {
        let queue = Arc::clone(&self.async_outcomes);
        spawn(async move {
            let info = detect_kiro_tools(fresh).await;
            if let Ok(mut q) = queue.lock() {
                q.push(AccountOpOutcome::ToolsDetected(info));
            }
            crate::events::repaint();
        });
    }

    pub fn poll_async(&mut self) {
        if let Ok(mut b) = bridge().lock() {
            if let Some((acc_id, mode)) = b.pending_tools_check.take() {
                self.open_tools_check(acc_id, mode);
            }
        }
        let items: Vec<AccountOpOutcome> = match self.async_outcomes.lock() {
            Ok(mut q) => q.drain(..).collect(),
            Err(_) => Vec::new(),
        };
        for item in items {
            match item {
                AccountOpOutcome::FinishedBusy(id) => {
                    self.busy_ids.remove(&id);
                }
                AccountOpOutcome::SwitchDone {
                    account_id,
                    email,
                    provider,
                    ide_res,
                } => {
                    self.busy_ids.remove(&account_id);
                    match ide_res {
                        Ok(res) => {
                            self.switch_modal = Some(SwitchModalState {
                                account_id,
                                email,
                                provider,
                                ide_result: Some(res),
                                cli_result: None,
                                ide_error: None,
                                cli_error: None,
                                restarting_ide: false,
                                restart_msg: None,
                            });
                        }
                        Err(err) => {
                            toast("error", format!("登录 Kiro IDE 失败: {err}"));
                        }
                    }
                }
                AccountOpOutcome::CliDone {
                    account_id,
                    email,
                    provider,
                    cli_res,
                } => {
                    self.busy_ids.remove(&account_id);
                    if let Some(m) = &mut self.tools_modal {
                        m.running_login = false;
                    }
                    match cli_res {
                        Ok(res) => {
                            self.tools_modal = None;
                            self.switch_modal = Some(SwitchModalState {
                                account_id,
                                email,
                                provider,
                                ide_result: None,
                                cli_result: Some(res),
                                ide_error: None,
                                cli_error: None,
                                restarting_ide: false,
                                restart_msg: None,
                            });
                        }
                        Err(err) => {
                            toast("error", format!("登录 Kiro CLI 失败: {err}"));
                        }
                    }
                }
                AccountOpOutcome::AllDone {
                    account_id,
                    email,
                    provider,
                    ide_res,
                    cli_res,
                } => {
                    self.busy_ids.remove(&account_id);
                    self.tools_modal = None;
                    let (ide_ok, ide_err) = match ide_res {
                        Ok(v) => (Some(v), None),
                        Err(e) => (None, Some(e)),
                    };
                    let (cli_ok, cli_err) = match cli_res {
                        Ok(v) => (Some(v), None),
                        Err(e) => (None, Some(e)),
                    };
                    self.switch_modal = Some(SwitchModalState {
                        account_id,
                        email,
                        provider,
                        ide_result: ide_ok,
                        cli_result: cli_ok,
                        ide_error: ide_err,
                        cli_error: cli_err,
                        restarting_ide: false,
                        restart_msg: None,
                    });
                }
                AccountOpOutcome::ToolsDetected(info) => {
                    if let Some(m) = &mut self.tools_modal {
                        m.loading = false;
                        m.info = Some(info);
                    }
                }
                AccountOpOutcome::IdeRestarted(res) => {
                    if let Some(m) = &mut self.switch_modal {
                        m.restarting_ide = false;
                        m.restart_msg = Some((res.started || res.quit, res.message.clone()));
                    }
                    if res.started {
                        toast("success", res.message);
                    } else {
                        toast("warning", res.message);
                    }
                }
            }
        }
    }

    pub fn trigger_refresh_single(&mut self, account_id: String, kind: BatchKind) {
        if self.busy_ids.contains(&account_id) {
            return;
        }
        self.busy_ids.insert(account_id.clone());
        let queue = Arc::clone(&self.async_outcomes);
        spawn(async move {
            let data = get_account_data();
            let Some(acc) = data.accounts.iter().find(|a| a.id == account_id).cloned() else {
                if let Ok(mut q) = queue.lock() {
                    q.push(AccountOpOutcome::FinishedBusy(account_id));
                }
                return;
            };
            match kind {
                BatchKind::Refresh => match refresh_account_token(&acc).await {
                    Ok(res) => {
                        let mut store = get_account_data();
                        if let Some(a) = store.accounts.iter_mut().find(|a| a.id == account_id) {
                            a.credentials.access_token = res.access_token;
                            a.credentials.refresh_token = res.refresh_token;
                            a.credentials.expires_at = now_ms() + res.expires_in * 1000;
                            if a.status == "expired" || a.status == "error" {
                                a.status = "active".to_string();
                                a.last_error = None;
                            }
                        }
                        set_account_data(store);
                        toast("success", format!("已刷新 {} 的 Token", acc.email));
                    }
                    Err(e) => {
                        let mut store = get_account_data();
                        if let Some(a) = store.accounts.iter_mut().find(|a| a.id == account_id) {
                            a.last_error = Some(e.clone());
                            a.last_checked_at = Some(now_ms());
                        }
                        set_account_data(store);
                        toast("error", format!("刷新 Token 失败: {e}"));
                    }
                },
                BatchKind::Check => match check_account_status(&acc).await {
                    Ok(snap) => {
                        let mut store = get_account_data();
                        if let Some(a) = store.accounts.iter_mut().find(|a| a.id == account_id) {
                            apply_snapshot_to_account(a, &snap);
                            append_usage_point(&a.id, &a.usage);
                        }
                        set_account_data(store);
                        toast("success", format!("已刷新 {} 的用量", acc.email));
                    }
                    Err(err) => {
                        let mut store = get_account_data();
                        if let Some(a) = store.accounts.iter_mut().find(|a| a.id == account_id) {
                            a.status = if err.is_banned { "banned" } else { "error" }.to_string();
                            a.last_error = Some(err.message.clone());
                            a.last_checked_at = Some(now_ms());
                        }
                        set_account_data(store);
                        toast("error", format!("查询用量失败: {}", err.message));
                    }
                },
                BatchKind::Both => {
                    let mut current_acc = acc.clone();
                    let mut token_err: Option<String> = None;
                    match refresh_account_token(&acc).await {
                        Ok(res) => {
                            current_acc.credentials.access_token = res.access_token;
                            current_acc.credentials.refresh_token = res.refresh_token;
                            current_acc.credentials.expires_at = now_ms() + res.expires_in * 1000;
                        }
                        Err(e) => {
                            token_err = Some(e);
                        }
                    }
                    match check_account_status(&current_acc).await {
                        Ok(snap) => {
                            let mut store = get_account_data();
                            if let Some(a) = store.accounts.iter_mut().find(|a| a.id == account_id) {
                                a.credentials = current_acc.credentials;
                                apply_snapshot_to_account(a, &snap);
                                append_usage_point(&a.id, &a.usage);
                            }
                            set_account_data(store);
                            toast("success", format!("已刷新 {} 的 Token 与用量", acc.email));
                        }
                        Err(err) => {
                            let mut store = get_account_data();
                            if let Some(a) = store.accounts.iter_mut().find(|a| a.id == account_id) {
                                a.status = if err.is_banned { "banned" } else { "error" }.to_string();
                                a.last_error = Some(token_err.unwrap_or_else(|| err.message.clone()));
                                a.last_checked_at = Some(now_ms());
                            }
                            set_account_data(store);
                            toast("error", format!("刷新失败: {}", err.message));
                        }
                    }
                }
            }
            if let Ok(mut q) = queue.lock() {
                q.push(AccountOpOutcome::FinishedBusy(account_id));
            }
            crate::events::repaint();
        });
    }

    pub fn trigger_switch_ide(&mut self, acc: &Account) {
        if self.busy_ids.contains(&acc.id) {
            return;
        }
        let account_id = acc.id.clone();
        let email = acc.email.clone();
        let provider = acc.idp.clone();
        let input = build_switch_input(acc);
        self.busy_ids.insert(account_id.clone());
        let queue = Arc::clone(&self.async_outcomes);
        spawn(async move {
            let res = switch_account(input).await;
            let mapped = match res {
                Ok(ok) => {
                    let mut store = get_account_data();
                    for a in &mut store.accounts {
                        if a.id == account_id {
                            a.is_active = true;
                            a.last_used_at = now_ms();
                            a.credentials.access_token = ok.access_token.clone();
                            a.credentials.refresh_token = ok.refresh_token.clone();
                            a.credentials.expires_at = now_ms() + ok.expires_in * 1000;
                            if let Some(arn) = &ok.profile_arn {
                                a.profile_arn = Some(arn.clone());
                            }
                            a.status = "active".to_string();
                            a.last_error = None;
                        } else {
                            a.is_active = false;
                        }
                    }
                    store.active_account_id = Some(account_id.clone());
                    set_account_data(store);
                    set_last_switched_account_id(Some(&account_id));
                    schedule_for_active_account();
                    toast("success", format!("已切换到 {email}"));
                    Ok(ok)
                }
                Err(err) => {
                    if err.is_banned {
                        let mut store = get_account_data();
                        if let Some(a) = store.accounts.iter_mut().find(|a| a.id == account_id) {
                            a.status = "banned".to_string();
                            a.last_error = Some(err.message.clone());
                        }
                        set_account_data(store);
                    }
                    Err(err.message)
                }
            };
            if let Ok(mut q) = queue.lock() {
                q.push(AccountOpOutcome::SwitchDone {
                    account_id,
                    email,
                    provider,
                    ide_res: mapped,
                });
            }
            crate::events::repaint();
        });
    }

    pub fn trigger_cli_or_all_with_check(&mut self, acc: &Account, mode: KiroToolsMode) {
        if self.busy_ids.contains(&acc.id) {
            return;
        }
        let account_id = acc.id.clone();
        self.tools_modal = Some(KiroToolsModalState {
            account_id: Some(account_id),
            mode,
            loading: true,
            info: None,
            skip_crew: false,
            running_login: false,
        });
        let queue = Arc::clone(&self.async_outcomes);
        let acc_clone = acc.clone();
        spawn(async move {
            let info = detect_kiro_tools(false).await;
            let ready = info.kiro_cli.installed && info.kiro_cli.db_exists && info.crew.installed;
            if ready {
                match mode {
                    KiroToolsMode::Cli => {
                        execute_cli_login(&acc_clone, queue).await;
                    }
                    KiroToolsMode::All => {
                        execute_all_login(&acc_clone, queue).await;
                    }
                }
            } else {
                if let Ok(mut q) = queue.lock() {
                    q.push(AccountOpOutcome::ToolsDetected(info));
                }
                crate::events::repaint();
            }
        });
    }

    pub fn trigger_portal(&self, acc: Account) {
        spawn(async move {
            if let Err(e) = open_account_portal(acc).await {
                toast("error", format!("打开控制台失败: {e}"));
            }
        });
    }

    pub fn execute_confirmed_action(&mut self) {
        let Some(action) = self.confirm_action.take() else {
            return;
        };
        match action {
            ConfirmAction::LogoutIde => {
                spawn(async move {
                    let _ = clear_kiro_sso_cache().await;
                    let mut store = get_account_data();
                    for a in &mut store.accounts {
                        a.is_active = false;
                    }
                    store.active_account_id = None;
                    set_account_data(store);
                    set_last_switched_account_id(None);
                    clear_proactive_renewal(Some("logout_ide"));
                    toast("success", "已退出 Kiro IDE 登录");
                    crate::events::repaint();
                });
            }
            ConfirmAction::LogoutCli => {
                spawn(async move {
                    match logout_kiro_cli().await {
                        Ok(_) => {
                            let mut store = get_account_data();
                            for a in &mut store.accounts {
                                a.is_active_cli = Some(false);
                            }
                            set_account_data(store);
                            toast("success", "已退出 Kiro CLI 登录");
                        }
                        Err(e) => toast("error", format!("退出 Kiro CLI 失败: {e}")),
                    }
                    crate::events::repaint();
                });
            }
            ConfirmAction::DeleteSingle { id, permanent } => {
                delete_or_trash_accounts(&[id], permanent);
                if self.detail_account_id.as_deref().is_some() && permanent {
                    self.drawer_open = false;
                }
            }
            ConfirmAction::DeleteBatch { ids, permanent } => {
                delete_or_trash_accounts(&ids, permanent);
            }
        }
    }

    pub fn show_overlays(
        &mut self,
        ctx: &egui::Context,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        store: &AccountStoreData,
    ) {
        // 1. Account Detail Drawer
        if self.drawer_open {
            if let Some(id) = self.detail_account_id.clone() {
                if let Some(acc) = store.accounts.iter().find(|a| a.id == id).cloned() {
                    let mut open = self.drawer_open;
                    let title = format!("账号详情 · {}", account_display_email(&acc, settings));
                    side_drawer(ctx, "account_detail_drawer", &title, 520.0, &mut open, |ui| {
                        self.render_drawer_body(ui, shared, settings, store, &acc);
                    });
                    self.drawer_open = open;
                } else {
                    self.drawer_open = false;
                }
            }
        }

        // 2. Switch / CLI Result Modal
        if let Some(mut modal) = self.switch_modal.take() {
            let mut open = true;
            let title = if modal.ide_result.is_some() && modal.cli_result.is_some() {
                "同时登录 IDE & CLI 结果"
            } else if modal.cli_result.is_some() {
                "Kiro CLI 登录结果"
            } else if modal.ide_result.as_ref().is_some_and(|r| r.verified) {
                "切换成功"
            } else if modal.ide_result.is_some() {
                "已写入，但校验未通过"
            } else {
                "Kiro IDE 切号结果"
            };
            let mut should_close = false;
            modal_window(ctx, "switch_result_modal", title, 640.0, &mut open, |ui| {
                should_close = self.render_switch_modal(ui, shared.palette, &mut modal);
            });
            if should_close {
                open = false;
            }
            if open {
                self.switch_modal = Some(modal);
            }
        }

        // 3. Kiro Tools Check Modal
        if let Some(mut modal) = self.tools_modal.take() {
            let mut open = true;
            modal_window(
                ctx,
                "kiro_tools_check_modal",
                "Kiro CLI / Crew 环境检查",
                560.0,
                &mut open,
                |ui| {
                    self.render_tools_modal(ui, shared.palette, store, &mut modal);
                },
            );
            if open {
                self.tools_modal = Some(modal);
            }
        }

        // 4. Confirm Modal
        if let Some(confirm) = self.confirm_action.clone() {
            let mut open = true;
            let (title, body, confirm_label, danger) = match &confirm {
                ConfirmAction::LogoutIde => (
                    "确认退出 Kiro IDE 登录",
                    "将清除本地 SSO Token 缓存并取消当前 IDE 激活标记。".to_string(),
                    "退出 IDE",
                    true,
                ),
                ConfirmAction::LogoutCli => (
                    "确认退出 Kiro CLI 登录",
                    "将清理 Kiro CLI SQLite 与系统凭据中的登录状态。".to_string(),
                    "退出 CLI",
                    true,
                ),
                ConfirmAction::DeleteSingle { permanent, .. } => (
                    if *permanent { "确认彻底删除账号" } else { "确认移入回收站" },
                    if *permanent {
                        "彻底删除后无法恢复，是否继续？".to_string()
                    } else {
                        "账号将移入回收站，可随时还原。".to_string()
                    },
                    if *permanent { "彻底删除" } else { "移入回收站" },
                    true,
                ),
                ConfirmAction::DeleteBatch { ids, permanent } => (
                    if *permanent { "确认批量彻底删除" } else { "确认批量移入回收站" },
                    format!(
                        "确定要{}选中的 {} 个账号吗？{}",
                        if *permanent { "彻底删除" } else { "移入回收站" },
                        ids.len(),
                        if *permanent { "此操作不可恢复。" } else { "" }
                    ),
                    if *permanent { "彻底删除" } else { "移入回收站" },
                    true,
                ),
            };
            let mut accepted = false;
            let mut cancel_clicked = false;
            modal_window(ctx, "account_confirm_modal", title, 400.0, &mut open, |ui| {
                ui.label(RichText::new(&body).size(14.0).color(shared.palette.text_primary));
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let kind = if danger { BtnKind::Danger } else { BtnKind::Primary };
                    if ant_button(ui, shared.palette, confirm_label, kind, BtnSize::Middle, None).clicked() {
                        accepted = true;
                    }
                    if ant_button(ui, shared.palette, "取消", BtnKind::Default, BtnSize::Middle, None).clicked() {
                        cancel_clicked = true;
                    }
                });
            });
            if cancel_clicked {
                open = false;
            }
            if accepted {
                self.execute_confirmed_action();
            } else if !open {
                self.confirm_action = None;
            }
        }
    }

    fn render_drawer_body(
        &mut self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        store: &AccountStoreData,
        acc: &Account,
    ) {
        let p = shared.palette;
        let busy = self.busy_ids.contains(&acc.id);
        let trashed = is_account_trashed(acc);
        let (st_text, _) = status_badge(&acc.status);
        let (sub_text, _) =
            subscription_badge(&acc.subscription.sub_type, acc.subscription.title.as_deref());
        let (idp_text, _) = idp_badge(&acc.idp);
        let (tok_text, _) = token_life_label(acc.credentials.expires_at);
        let tok_expired = acc.credentials.expires_at <= now_ms();

        // Action toolbar at top of drawer
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
            if !trashed {
                let login_resp = ant_button(
                    ui,
                    p,
                    "快捷登录 ▾",
                    BtnKind::Primary,
                    BtnSize::Small,
                    Some(Icon::ExternalLink),
                );
                egui::Popup::menu(&login_resp)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        if ui.add_enabled(!busy, egui::Button::new("登录 Kiro IDE")).clicked() {
                            self.trigger_switch_ide(acc);
                            ui.close();
                        }
                        if ui.add_enabled(!busy, egui::Button::new("登录 Kiro CLI（含 KiroCrew）")).clicked() {
                            self.trigger_cli_or_all_with_check(acc, KiroToolsMode::Cli);
                            ui.close();
                        }
                        if !acc.is_active && acc.is_active_cli != Some(true) {
                            if ui.add_enabled(!busy, egui::Button::new("全部登录")).clicked() {
                                self.trigger_cli_or_all_with_check(acc, KiroToolsMode::All);
                                ui.close();
                            }
                        }
                        if acc.is_active || acc.is_active_cli == Some(true) {
                            ui.separator();
                        }
                        if acc.is_active && ui.button(RichText::new("退出 Kiro IDE").color(p.danger)).clicked() {
                            self.confirm_action = Some(ConfirmAction::LogoutIde);
                            ui.close();
                        }
                        if acc.is_active_cli == Some(true) && ui.button(RichText::new("退出 Kiro CLI").color(p.danger)).clicked() {
                            self.confirm_action = Some(ConfirmAction::LogoutCli);
                            ui.close();
                        }
                    });

                let ref_resp = ant_button(ui, p, "刷新 ▾", BtnKind::Default, BtnSize::Small, Some(Icon::Refresh));
                egui::Popup::menu(&ref_resp)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        if ui.add_enabled(!busy, egui::Button::new("刷新密钥")).clicked() {
                            self.trigger_refresh_single(acc.id.clone(), BatchKind::Refresh);
                            ui.close();
                        }
                        if ui.add_enabled(!busy, egui::Button::new("刷新用量")).clicked() {
                            self.trigger_refresh_single(acc.id.clone(), BatchKind::Check);
                            ui.close();
                        }
                        if ui.add_enabled(!busy, egui::Button::new("全部刷新")).clicked() {
                            self.trigger_refresh_single(acc.id.clone(), BatchKind::Both);
                            ui.close();
                        }
                    });

                if ant_button(ui, p, "复制 OIDC", BtnKind::Default, BtnSize::Small, Some(Icon::Copy)).clicked() {
                    copy_oidc_json(acc);
                }
                if ant_button(ui, p, "对话测活", BtnKind::Default, BtnSize::Small, Some(Icon::Zap)).clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Test(acc.id.clone())));
                }
                if ant_button(ui, p, "API Key", BtnKind::Default, BtnSize::Small, Some(Icon::Key)).clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::CreateApiKey(acc.id.clone())));
                }
                if ant_button(ui, p, "趋势", BtnKind::Default, BtnSize::Small, Some(Icon::Activity)).clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::UsageHistory(acc.id.clone())));
                }
                if ant_button(ui, p, "模型", BtnKind::Default, BtnSize::Small, None).clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::ModelList(acc.id.clone())));
                }
                if ant_button(ui, p, "前往官网", BtnKind::Default, BtnSize::Small, Some(Icon::Globe)).clicked() {
                    self.trigger_portal(acc.clone());
                }
            }
            if ant_button(ui, p, "编辑", BtnKind::Default, BtnSize::Small, None).clicked() {
                shared.push(UiAction::OpenAccountModal(AccountModalRequest::Edit(acc.id.clone())));
            }
            if ant_button(ui, p, "导出", BtnKind::Default, BtnSize::Small, None).clicked() {
                shared.push(UiAction::OpenAccountModal(AccountModalRequest::Export(vec![acc.id.clone()])));
            }
            if trashed && ant_button(ui, p, "还原", BtnKind::Default, BtnSize::Small, None).clicked() {
                restore_accounts(&[acc.id.clone()]);
            }
            if ant_button(
                ui,
                p,
                if trashed { "彻底删除" } else { "移入回收站" },
                BtnKind::Danger,
                BtnSize::Small,
                Some(Icon::Trash),
            )
            .clicked()
            {
                if settings.confirm_before_delete {
                    self.confirm_action = Some(ConfirmAction::DeleteSingle {
                        id: acc.id.clone(),
                        permanent: trashed,
                    });
                } else {
                    delete_or_trash_accounts(&[acc.id.clone()], trashed);
                }
            }
        });

        ui.add_space(12.0);

        if let Some(err) = acc.last_error.as_deref().filter(|s| !s.trim().is_empty()) {
            ant_alert(ui, p, TagColor::Error, err, None);
            ui.add_space(12.0);
        }

        // 基本信息 (a-descriptions bordered)
        ui.label(strong("基本信息", 15.0).color(p.text_primary));
        ui.add_space(8.0);
        Frame::new()
            .stroke(Stroke::new(1.0, p.border_secondary))
            .corner_radius(CornerRadius::same(8))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ant_descriptions_row(ui, p, "状态", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let _ = ant_tag(ui, p, st_text, status_tag_color(&acc.status));
                        if acc.is_active {
                            let _ = ant_tag(ui, p, "IDE 使用中", TagColor::Success);
                        }
                        if acc.is_active_cli == Some(true) {
                            let _ = ant_tag(ui, p, "CLI 使用中", TagColor::Processing);
                        }
                    });
                });
                ant_descriptions_row(ui, p, "登录方式", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let _ = ant_tag(ui, p, idp_text, idp_tag_color(&acc.idp));
                        if let Some(am) = &acc.credentials.auth_method {
                            ui.label(RichText::new(am).size(12.5).color(p.text_muted));
                        }
                    });
                });
                ant_descriptions_row(ui, p, "邮箱", |ui| {
                    kv_copy_inline(ui, p, &account_display_email(acc, settings), Some(&acc.email), "邮箱");
                });
                let nick_shown = acc
                    .nickname
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|n| {
                        if privacy_enabled_for(settings, "nickname") {
                            mask_nickname(n)
                        } else {
                            n.to_string()
                        }
                    })
                    .unwrap_or_else(|| "-".to_string());
                ant_descriptions_row(ui, p, "昵称", |ui| {
                    ui.label(RichText::new(nick_shown).size(13.0).color(p.text_primary));
                });
                let note_shown = account_display_note(acc, settings);
                ant_descriptions_row(ui, p, "备注", |ui| {
                    ui.label(
                        RichText::new(if note_shown.is_empty() { "-" } else { &note_shown })
                            .size(13.0)
                            .color(p.text_primary),
                    );
                });
                if let Some(uid) = acc.user_id.as_deref().filter(|s| !s.is_empty()) {
                    ant_descriptions_row(ui, p, "User ID", |ui| {
                        kv_copy_inline(ui, p, uid, Some(uid), "User ID");
                    });
                }
                let region = acc.credentials.region.as_deref().unwrap_or("us-east-1");
                ant_descriptions_row(ui, p, "区域", |ui| {
                    ui.label(RichText::new(region).size(13.0).color(p.text_primary));
                });
                let gids = group_ids_of_account(acc);
                if !gids.is_empty() {
                    let groups = store.groups.as_deref().unwrap_or(&[]);
                    ant_descriptions_row(ui, p, "分组", |ui| {
                        ui.horizontal_wrapped(|ui| {
                            for gid in gids {
                                let name = groups
                                    .iter()
                                    .find(|g| g.id == gid)
                                    .map(|g| g.name.as_str())
                                    .unwrap_or(&gid);
                                let _ = soft_tag(ui, p, name, TagColor::Purple, None, false);
                            }
                        });
                    });
                }
                ant_descriptions_row(ui, p, "添加时间", |ui| {
                    ui.label(
                        RichText::new(format_full_datetime(Some(acc.created_at)))
                            .size(13.0)
                            .color(p.text_primary),
                    );
                });
                ant_descriptions_row(ui, p, "最后检查", |ui| {
                    ui.label(
                        RichText::new(format_checked_at(acc.last_checked_at))
                            .size(13.0)
                            .color(p.text_primary),
                    );
                });
            });

        ui.add_space(14.0);

        // 订阅
        ui.label(strong("订阅", 15.0).color(p.text_primary));
        ui.add_space(8.0);
        Frame::new()
            .stroke(Stroke::new(1.0, p.border_secondary))
            .corner_radius(CornerRadius::same(8))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ant_descriptions_row(ui, p, "套餐", |ui| {
                    if soft_tag(
                        ui,
                        p,
                        &sub_text,
                        sub_tag_color(&acc.subscription.sub_type),
                        Some(Icon::Info),
                        true,
                    )
                    .clicked()
                    {
                        shared.push(UiAction::OpenAccountModal(AccountModalRequest::Subscription(
                            acc.id.clone(),
                        )));
                    }
                });
                ant_descriptions_row(ui, p, "原始类型", |ui| {
                    let raw = acc.subscription.raw_type.as_deref().unwrap_or("-");
                    ui.label(RichText::new(raw).size(12.5).monospace().color(p.text_primary));
                });
                ant_descriptions_row(ui, p, "下次重置", |ui| {
                    let reset_d = format_date_str(acc.usage.next_reset_date.as_deref());
                    let suffix = acc
                        .subscription
                        .days_remaining
                        .map(|d| format!("（{d} 天后）"))
                        .unwrap_or_default();
                    ui.label(RichText::new(format!("{reset_d}{suffix}")).size(13.0).color(p.text_primary));
                });
            });

        ui.add_space(14.0);

        // 积分与用量
        let prec = settings.usage_precision;
        ui.horizontal(|ui| {
            ui.label(strong("积分与用量", 15.0).color(p.text_primary));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    strong(
                        &format!("{}%", format_percent_text(acc.usage.percent_used * 100.0)),
                        14.0,
                    )
                    .color(usage_color(acc.usage.percent_used)),
                );
            });
        });
        ui.add_space(6.0);
        quota_bar(ui, p, acc.usage.current, acc.usage.limit, 8.0);
        ui.add_space(4.0);
        ui.label(
            RichText::new(format!(
                "总计 {} Credits",
                format_credits_pair(Some(acc.usage.current), Some(acc.usage.limit), prec, false)
            ))
            .size(12.5)
            .color(p.text_muted),
        );
        ui.add_space(8.0);
        Frame::new()
            .stroke(Stroke::new(1.0, p.border_secondary))
            .corner_radius(CornerRadius::same(8))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                if let (Some(bc), Some(bl)) = (acc.usage.base_current, acc.usage.base_limit) {
                    ant_descriptions_row(ui, p, "基础额度", |ui| {
                        ui.label(
                            RichText::new(format_credits_pair(Some(bc), Some(bl), prec, false))
                                .size(13.0),
                        );
                    });
                }
                if let (Some(fc), Some(fl)) =
                    (acc.usage.free_trial_current, acc.usage.free_trial_limit)
                {
                    let exp = format_date_str(acc.usage.free_trial_expiry.as_deref());
                    let val = if exp == "-" {
                        format_credits_pair(Some(fc), Some(fl), prec, false)
                    } else {
                        format!(
                            "{}（{exp} 到期）",
                            format_credits_pair(Some(fc), Some(fl), prec, false)
                        )
                    };
                    ant_descriptions_row(ui, p, "试用额度", |ui| {
                        ui.label(RichText::new(val).size(13.0));
                    });
                }
                if let Some(bonuses) = &acc.usage.bonuses {
                    for b in bonuses {
                        let label = if b.name.is_empty() { "奖励额度" } else { &b.name };
                        let pair = format_credits_pair(Some(b.current), Some(b.limit), prec, false);
                        let exp = format_date_str(b.expires_at.as_deref());
                        let val = if exp != "-" {
                            format!("{pair}（{exp} 到期）")
                        } else {
                            pair
                        };
                        ant_descriptions_row(ui, p, label, |ui| {
                            ui.label(RichText::new(val).size(13.0));
                        });
                    }
                }
                if let Some(rd) = &acc.usage.resource_detail {
                    if rd.overage_enabled.is_some() || rd.overage_rate.is_some() {
                        let enabled = rd.overage_enabled.unwrap_or(false);
                        let rate = rd
                            .overage_rate
                            .map(|r| format!("{r}/credit"))
                            .unwrap_or_default();
                        let cap = rd
                            .overage_cap
                            .map(|c| format!(" 上限 {}", format_credits(Some(c), prec)))
                            .unwrap_or_default();
                        ant_descriptions_row(ui, p, "超额费率", |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(format!("{rate}{cap}")).size(13.0));
                                let _ = ant_tag(
                                    ui,
                                    p,
                                    if enabled { "已开启" } else { "未开启" },
                                    if enabled {
                                        TagColor::Orange
                                    } else {
                                        TagColor::Default
                                    },
                                );
                            });
                        });
                    }
                }
            });

        ui.add_space(14.0);

        // 凭证
        ui.horizontal(|ui| {
            ui.label(strong("凭证", 15.0).color(p.text_primary));
            let label = if self.reveal_secrets { "隐藏" } else { "显示" };
            if ant_button(ui, p, label, BtnKind::Link, BtnSize::Small, None).clicked() {
                self.reveal_secrets = !self.reveal_secrets;
            }
        });
        ui.add_space(6.0);
        ant_alert(
            ui,
            p,
            if tok_expired {
                TagColor::Warning
            } else {
                TagColor::Processing
            },
            &format!("Access Token 有效期：{tok_text}"),
            None,
        );
        ui.add_space(8.0);
        let show = self.reveal_secrets;
        secret_row(ui, p, "Refresh Token", &acc.credentials.refresh_token, show);
        secret_row(ui, p, "Access Token", &acc.credentials.access_token, show);
        if let Some(cid) = acc.credentials.client_id.as_deref().filter(|s| !s.is_empty()) {
            secret_row(ui, p, "Client ID", cid, show);
        }
        if let Some(cs) = acc.credentials.client_secret.as_deref().filter(|s| !s.is_empty()) {
            secret_row(ui, p, "Client Secret", cs, show);
        }
        if let Some(arn) = acc.profile_arn.as_deref().filter(|s| !s.is_empty()) {
            secret_row(ui, p, "Profile ARN", arn, true);
        }
        if let Some(url) = acc.credentials.start_url.as_deref().filter(|s| !s.is_empty()) {
            secret_row(ui, p, "Start URL", url, true);
        }
        if let Some(pw) = acc.password.as_deref().filter(|s| !s.is_empty()) {
            secret_row(ui, p, "注册密码", pw, show);
        }
    }

    fn render_switch_modal(
        &mut self,
        ui: &mut egui::Ui,
        p: &ThemePalette,
        modal: &mut SwitchModalState,
    ) -> bool {
        let mut should_close = false;
        if let Some(res) = &modal.ide_result {
            ui.label(
                RichText::new(format!("账号 {} 的凭证已写入 Kiro IDE。", modal.email))
                    .size(14.0)
                    .color(p.text_primary),
            );
            ui.add_space(10.0);
            if res.verified {
                ant_alert(
                    ui,
                    p,
                    TagColor::Success,
                    "已用新 Token 实测通过用量接口，凭证可用",
                    None,
                );
            } else {
                ant_alert(
                    ui,
                    p,
                    TagColor::Warning,
                    &format!(
                        "校验未通过：{}",
                        res.verify_error
                            .as_deref()
                            .unwrap_or("用量接口没有返回可识别的结果")
                    ),
                    Some("凭证已经落盘，IDE 重启后可能仍然可用。若 IDE 报 Invalid token，请刷新该账号的用量后重试切换。"),
                );
            }
            ui.add_space(10.0);

            kv_path_row(ui, p, "Token 文件", &res.token_path);
            if let Some(reg) = &res.client_reg_path {
                kv_path_row(ui, p, "客户端注册", reg);
            }
            if let Some(arn) = res.profile_arn.as_deref().filter(|s| !s.is_empty()) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("profileArn:").size(12.5).color(p.text_muted));
                    if ui
                        .add(
                            egui::Label::new(
                                RichText::new(arn).size(12.0).monospace().color(p.text_primary),
                            )
                            .sense(Sense::click()),
                        )
                        .on_hover_text("点击复制")
                        .clicked()
                    {
                        let _ = copy_to_clipboard(arn);
                        toast("success", "profileArn 已复制");
                    }
                });
            }
            if let Some(notes) = &res.notes {
                if !notes.is_empty() {
                    ui.add_space(8.0);
                    Frame::new()
                        .fill(p.bg_block)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            for n in notes {
                                ui.label(
                                    RichText::new(format!("• {n}"))
                                        .size(12.0)
                                        .color(p.text_muted),
                                );
                            }
                        });
                }
            }
            ui.add_space(8.0);
            ui.label(
                RichText::new("已经在运行的 IDE 仍握着上一个账号的 Token，需要重启才会重新读取凭证。")
                    .size(12.0)
                    .color(p.text_muted),
            );
        } else if let Some(err) = &modal.ide_error {
            ant_alert(ui, p, TagColor::Error, "Kiro IDE 登录失败", Some(err));
        }

        if let Some(cli) = &modal.cli_result {
            if modal.ide_result.is_some() || modal.ide_error.is_some() {
                ui.add_space(10.0);
            }
            ui.label(
                RichText::new(format!("账号 {} 的凭证已写入 Kiro CLI。", modal.email))
                    .size(14.0)
                    .color(p.text_primary),
            );
            ui.add_space(8.0);
            ant_alert(
                ui,
                p,
                if cli.verified { TagColor::Success } else { TagColor::Warning },
                if cli.verified {
                    "Kiro CLI 凭证已写入并通过校验"
                } else {
                    "Kiro CLI 凭证已写入（待校验）"
                },
                cli.verify_error.as_deref(),
            );
            ui.add_space(8.0);
            kv_path_row(ui, p, "CLI DB", &cli.db_path);
            if let Some(bk) = &cli.backup_path {
                ui.label(RichText::new(format!("备份路径: {bk}")).size(12.0).color(p.text_muted));
            }
            if !cli.notes.is_empty() {
                ui.add_space(6.0);
                Frame::new()
                    .fill(p.bg_block)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        for n in &cli.notes {
                            ui.label(RichText::new(format!("• {n}")).size(12.0).color(p.text_muted));
                        }
                    });
            }
        } else if let Some(err) = &modal.cli_error {
            if modal.ide_result.is_some() || modal.ide_error.is_some() {
                ui.add_space(8.0);
            }
            ant_alert(ui, p, TagColor::Error, "Kiro CLI 登录失败", Some(err));
        }

        if let Some((ok, msg)) = &modal.restart_msg {
            ui.add_space(8.0);
            ant_alert(
                ui,
                p,
                if *ok { TagColor::Success } else { TagColor::Warning },
                msg,
                None,
            );
        }

        ui.add_space(14.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if modal.ide_result.is_some() {
                let lbl = if modal.restarting_ide {
                    "正在重启 Kiro IDE…"
                } else {
                    "重启 Kiro IDE"
                };
                if ui
                    .add_enabled_ui(!modal.restarting_ide, |ui| {
                        ant_button(ui, p, lbl, BtnKind::Primary, BtnSize::Middle, Some(Icon::Refresh))
                    })
                    .inner
                    .clicked()
                {
                    modal.restarting_ide = true;
                    let queue = Arc::clone(&self.async_outcomes);
                    spawn(async move {
                        let res = restart_kiro_ide().await;
                        if let Ok(mut q) = queue.lock() {
                            q.push(AccountOpOutcome::IdeRestarted(res));
                        }
                        crate::events::repaint();
                    });
                }
                if ant_button(ui, p, "稍后手动重启", BtnKind::Default, BtnSize::Middle, None).clicked() {
                    should_close = true;
                }
            } else if ant_button(ui, p, "完成", BtnKind::Primary, BtnSize::Middle, None).clicked() {
                should_close = true;
            }
        });
        should_close
    }

    fn render_tools_modal(
        &mut self,
        ui: &mut egui::Ui,
        p: &ThemePalette,
        store: &AccountStoreData,
        modal: &mut KiroToolsModalState,
    ) {
        if modal.loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("正在检测本机 Kiro CLI 与 Crew 环境…");
            });
            return;
        }
        let Some(info) = &modal.info else {
            ui.label("未能获取本机检测结果");
            return;
        };

        let os_cmd = match info.platform.as_str() {
            "darwin" => "curl -fsSL https://cli.kiro.dev/install | bash",
            "win32" => "irm https://cli.kiro.dev/install.ps1 | iex",
            _ => "curl -fsSL https://cli.kiro.dev/install | bash",
        };
        let crew_cmd = "npm i -g @kiro-cli/crew";

        section_card(ui, p, |ui| {
            ui.horizontal(|ui| {
                ui.label(strong("Kiro CLI 状态", 14.0));
                if info.kiro_cli.installed {
                    let _ = ant_tag(ui, p, "已安装", TagColor::Success);
                } else {
                    let _ = ant_tag(ui, p, "未安装", TagColor::Error);
                }
                if info.kiro_cli.db_exists {
                    let _ = ant_tag(ui, p, "DB 已初始化", TagColor::Success);
                } else {
                    let _ = ant_tag(ui, p, "DB 未初始化", TagColor::Warning);
                }
            });
            if let Some(path) = &info.kiro_cli.path {
                ui.label(RichText::new(format!("路径: {path}")).size(12.0).monospace().color(p.text_muted));
            }
            if !info.kiro_cli.installed || !info.kiro_cli.db_exists {
                ui.add_space(4.0);
                ui.label(RichText::new("安装 / 初始化命令：").size(12.0).color(p.text_muted));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(os_cmd).size(12.0).monospace());
                    if ant_button(ui, p, "复制", BtnKind::Link, BtnSize::Small, Some(Icon::Copy)).clicked() {
                        let _ = copy_to_clipboard(os_cmd);
                        toast("success", "已复制安装命令");
                    }
                    if ant_button(ui, p, "下载页", BtnKind::Link, BtnSize::Small, Some(Icon::ExternalLink)).clicked() {
                        spawn(async {
                            let _ = open_url("https://kiro.dev/docs/cli/installation/", None).await;
                        });
                    }
                });
                if !info.kiro_cli.db_exists && info.kiro_cli.installed {
                    ui.label(
                        RichText::new("请至少运行一次 `kiro-cli --version` 或 `kiro-cli login` 以生成本地 auth DB。")
                            .size(12.0)
                            .color(p.warning),
                    );
                }
            }
        });

        ui.add_space(6.0);

        section_card(ui, p, |ui| {
            ui.horizontal(|ui| {
                ui.label(strong("Crew 状态", 14.0));
                if info.crew.installed {
                    let _ = ant_tag(ui, p, "已安装", TagColor::Success);
                } else {
                    let _ = ant_tag(ui, p, "未检测到", TagColor::Warning);
                }
            });
            if let Some(path) = &info.crew.path {
                ui.label(RichText::new(format!("路径: {path}")).size(12.0).monospace().color(p.text_muted));
            }
            if !info.crew.installed {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(crew_cmd).size(12.0).monospace());
                    if ant_button(ui, p, "复制", BtnKind::Link, BtnSize::Small, Some(Icon::Copy)).clicked() {
                        let _ = copy_to_clipboard(crew_cmd);
                        toast("success", "已复制 Crew 安装命令");
                    }
                });
                ui.checkbox(&mut modal.skip_crew, "跳过 Crew 检查继续登录");
            }
        });

        ui.add_space(10.0);
        let can_proceed = modal.account_id.is_some()
            && info.kiro_cli.installed
            && info.kiro_cli.db_exists
            && (info.crew.installed || modal.skip_crew)
            && !modal.running_login;

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(acc_id) = modal.account_id.clone() {
                let lbl = match modal.mode {
                    KiroToolsMode::Cli => "继续登录 CLI",
                    KiroToolsMode::All => "继续同时登录",
                };
                if ui
                    .add_enabled_ui(can_proceed, |ui| {
                        ant_button(ui, p, lbl, BtnKind::Primary, BtnSize::Middle, None)
                    })
                    .inner
                    .clicked()
                {
                    if let Some(acc) = store.accounts.iter().find(|a| a.id == acc_id).cloned() {
                        modal.running_login = true;
                        self.busy_ids.insert(acc.id.clone());
                        let queue = Arc::clone(&self.async_outcomes);
                        let mode = modal.mode;
                        spawn(async move {
                            match mode {
                                KiroToolsMode::Cli => execute_cli_login(&acc, queue).await,
                                KiroToolsMode::All => execute_all_login(&acc, queue).await,
                            }
                        });
                    }
                }
            }
            if ant_button(ui, p, "重新检测", BtnKind::Default, BtnSize::Middle, Some(Icon::Refresh)).clicked() {
                modal.loading = true;
                self.detect_tools(true);
            }
        });
    }
}

async fn execute_cli_login(acc: &Account, queue: Arc<Mutex<Vec<AccountOpOutcome>>>) {
    let input = build_cli_input(acc);
    let res = login_account_to_cli(input).await;
    if let Ok(ref ok) = res {
        let mut store = get_account_data();
        for a in &mut store.accounts {
            if a.id == acc.id {
                a.is_active_cli = Some(true);
                a.last_used_at = now_ms();
                a.credentials.access_token = ok.access_token.clone();
                a.credentials.refresh_token = ok.refresh_token.clone();
                a.credentials.expires_at = now_ms() + ok.expires_in * 1000;
            } else {
                a.is_active_cli = Some(false);
            }
        }
        set_account_data(store);
        toast("success", format!("已登录 {} 到 Kiro CLI", acc.email));
    }
    if let Ok(mut q) = queue.lock() {
        q.push(AccountOpOutcome::CliDone {
            account_id: acc.id.clone(),
            email: acc.email.clone(),
            provider: acc.idp.clone(),
            cli_res: res,
        });
    }
    crate::events::repaint();
}

async fn execute_all_login(acc: &Account, queue: Arc<Mutex<Vec<AccountOpOutcome>>>) {
    let ide_res = switch_account(build_switch_input(acc)).await;
    let ide_mapped = match &ide_res {
        Ok(ok) => {
            let mut store = get_account_data();
            for a in &mut store.accounts {
                if a.id == acc.id {
                    a.is_active = true;
                    a.last_used_at = now_ms();
                    a.credentials.access_token = ok.access_token.clone();
                    a.credentials.refresh_token = ok.refresh_token.clone();
                    a.credentials.expires_at = now_ms() + ok.expires_in * 1000;
                    if let Some(arn) = &ok.profile_arn {
                        a.profile_arn = Some(arn.clone());
                    }
                    a.status = "active".to_string();
                    a.last_error = None;
                } else {
                    a.is_active = false;
                }
            }
            store.active_account_id = Some(acc.id.clone());
            set_account_data(store);
            set_last_switched_account_id(Some(&acc.id));
            schedule_for_active_account();
            Ok(ok.clone())
        }
        Err(err) => Err(err.message.clone()),
    };

    let mut acc_for_cli = acc.clone();
    if let Ok(ref ok) = ide_mapped {
        acc_for_cli.credentials.access_token = ok.access_token.clone();
        acc_for_cli.credentials.refresh_token = ok.refresh_token.clone();
    }
    let cli_res = login_account_to_cli(build_cli_input(&acc_for_cli)).await;
    if let Ok(ref ok) = cli_res {
        let mut store = get_account_data();
        for a in &mut store.accounts {
            if a.id == acc.id {
                a.is_active_cli = Some(true);
                a.last_used_at = now_ms();
                a.credentials.access_token = ok.access_token.clone();
                a.credentials.refresh_token = ok.refresh_token.clone();
                a.credentials.expires_at = now_ms() + ok.expires_in * 1000;
            } else {
                a.is_active_cli = Some(false);
            }
        }
        set_account_data(store);
    }

    if ide_mapped.is_ok() && cli_res.is_ok() {
        toast("success", format!("已同时登录 {} 到 IDE 与 CLI", acc.email));
    } else if ide_mapped.is_ok() || cli_res.is_ok() {
        toast("warning", "部分登录成功，请查看结果弹窗");
    } else {
        toast("error", "IDE 与 CLI 登录均失败");
    }

    if let Ok(mut q) = queue.lock() {
        q.push(AccountOpOutcome::AllDone {
            account_id: acc.id.clone(),
            email: acc.email.clone(),
            provider: acc.idp.clone(),
            ide_res: ide_mapped,
            cli_res,
        });
    }
    crate::events::repaint();
}

pub(crate) fn apply_snapshot_to_account(a: &mut Account, snap: &crate::types::AccountSnapshot) {
    if !snap.email.is_empty() {
        a.email = snap.email.clone();
    }
    if snap.user_id.is_some() {
        a.user_id = snap.user_id.clone();
    }
    if let Some(idp) = &snap.idp {
        if !idp.is_empty() {
            a.idp = idp.clone();
        }
    }
    if let Some(at) = &snap.access_token {
        if !at.is_empty() {
            a.credentials.access_token = at.clone();
        }
    }
    if let Some(rt) = &snap.refresh_token {
        if !rt.is_empty() {
            a.credentials.refresh_token = rt.clone();
        }
    }
    if let Some(exp) = snap.expires_in {
        a.credentials.expires_at = now_ms() + exp * 1000;
    }
    if snap.profile_arn.is_some() {
        a.profile_arn = snap.profile_arn.clone();
    }
    a.subscription = snap.subscription.clone();
    a.usage = snap.usage.clone();
    a.status = "active".to_string();
    a.last_error = None;
    a.last_checked_at = Some(now_ms());
}

fn delete_or_trash_accounts(ids: &[String], permanent: bool) {
    if ids.is_empty() {
        return;
    }
    if permanent {
        let (_, removed) = delete_account_data(ids);
        forget_switched_accounts(ids);
        toast("success", format!("已彻底删除 {removed} 个账号"));
    } else {
        let id_set: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let mut store = get_account_data();
        let ts = now_ms();
        let mut count = 0usize;
        for acc in &mut store.accounts {
            if id_set.contains(acc.id.as_str()) && !is_account_trashed(acc) {
                acc.trashed_at = Some(ts);
                acc.is_active = false;
                acc.is_active_cli = Some(false);
                count += 1;
            }
        }
        if let Some(active) = &store.active_account_id {
            if id_set.contains(active.as_str()) {
                store.active_account_id = None;
            }
        }
        set_account_data(store);
        toast("success", format!("已将 {count} 个账号移入回收站"));
    }
}

fn restore_accounts(ids: &[String]) {
    let id_set: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let mut store = get_account_data();
    let mut count = 0usize;
    for acc in &mut store.accounts {
        if id_set.contains(acc.id.as_str()) && is_account_trashed(acc) {
            acc.trashed_at = None;
            count += 1;
        }
    }
    set_account_data(store);
    toast("success", format!("已还原 {count} 个账号"));
}

fn kv_copy_inline(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    shown: &str,
    raw: Option<&str>,
    label: &str,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(shown).size(13.0).color(p.text_primary));
        if let Some(r) = raw.filter(|s| !s.is_empty()) {
            if ant_button(ui, p, "复制", BtnKind::Link, BtnSize::Small, Some(Icon::Copy)).clicked() {
                let _ = copy_to_clipboard(r);
                toast("success", format!("已复制{label}"));
            }
        }
    });
}

fn kv_path_row(ui: &mut egui::Ui, p: &ThemePalette, label: &str, path: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!("{label}:")).size(12.5).color(p.text_muted));
        if ui
            .add(
                egui::Label::new(
                    RichText::new(path).size(12.0).monospace().color(p.text_primary),
                )
                .sense(Sense::click()),
            )
            .on_hover_text("点击在文件管理器中定位")
            .clicked()
        {
            reveal_exported(Path::new(path));
        }
    });
}

fn secret_row(ui: &mut egui::Ui, p: &ThemePalette, label: &str, raw: &str, reveal: bool) {
    if raw.is_empty() {
        return;
    }
    let shown = if reveal {
        raw.to_string()
    } else {
        let chars: Vec<char> = raw.chars().collect();
        if chars.len() > 14 {
            format!(
                "{}••••••••{}",
                chars[..6].iter().collect::<String>(),
                chars[chars.len() - 4..].iter().collect::<String>()
            )
        } else {
            "••••••••".to_string()
        }
    };
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.0).color(p.text_muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ant_button(ui, p, "复制", BtnKind::Link, BtnSize::Small, Some(Icon::Copy)).clicked() {
                let _ = copy_to_clipboard(raw);
                toast("success", format!("已复制 {label}"));
            }
        });
    });
    Frame::new()
        .fill(p.bg_code)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(shown).size(12.0).monospace().color(p.text_primary));
        });
    ui.add_space(6.0);
}

// ============ AccountsViewState 主视图 ============

#[derive(Default)]
pub struct AccountsViewState {
    pub filter: AccountFilter,
    pub sort_key: AccountSortKey,
    pub sort_dir: SortDir,
    pub selected_ids: HashSet<String>,
    pub selection_anchor: Option<String>,
    pub filter_panel_open: bool,
    pub group_panel_open: bool,
    pub privacy_panel_open: bool,
    pub recent_usage: HashMap<String, RecentUsage>,
    pub recent_loaded_at: i64,
    pub scheduler_snap: AccountSchedulerSnapshot,
    pub(crate) actions: AccountLoginDrawerState,
    pub cached_row_height: f32,
    pub cached_row_mode: String,
}

impl AccountsViewState {
    pub fn on_event(&mut self, event: &AppEvent) {
        match event {
            AppEvent::AccountsChanged => {
                self.recent_loaded_at = 0;
            }
            AppEvent::SchedulerTick | AppEvent::RefreshLogUpdated(_) => {
                self.scheduler_snap = scheduler_snapshot();
            }
            _ => {}
        }
    }

    fn consume_bridge(&mut self) {
        if let Ok(mut b) = bridge().lock() {
            if b.reset_filter {
                b.reset_filter = false;
                self.filter.group_ids.clear();
                self.filter.queries.clear();
                self.filter.search.clear();
                self.filter.trash_view = false;
            }
            if let Some(q) = b.pending_batch_query.take() {
                self.filter.queries = q;
            }
        }
    }

    fn ensure_recent_usage(&mut self, store: &AccountStoreData) {
        let now = now_ms();
        if !matches!(self.sort_key, AccountSortKey::Recent30 | AccountSortKey::Recent60) {
            return;
        }
        if now - self.recent_loaded_at < 30_000 && !self.recent_usage.is_empty() {
            return;
        }
        let ids: Vec<String> = store.accounts.iter().map(|a| a.id.clone()).collect();
        self.recent_usage = get_recent_usage(&ids, Some(now));
        self.recent_loaded_at = now;
    }

    fn filtered_and_sorted<'a>(
        &self,
        store: &'a AccountStoreData,
        now: i64,
    ) -> (Vec<&'a Account>, usize) {
        let search = self.filter.search.trim().to_lowercase();
        let query_set: Vec<String> = self
            .filter
            .queries
            .iter()
            .map(|q| q.trim().to_lowercase())
            .filter(|q| !q.is_empty())
            .collect();

        let usage_min = parse_bound(&self.filter.usage_min);
        let usage_max = parse_bound(&self.filter.usage_max);
        let credit_min = parse_bound(&self.filter.credit_min);
        let credit_max = parse_bound(&self.filter.credit_max);
        let rem_min = parse_bound(&self.filter.remaining_min);
        let rem_max = parse_bound(&self.filter.remaining_max);
        let days_min = parse_bound(&self.filter.days_remaining_min);
        let days_max = parse_bound(&self.filter.days_remaining_max);
        let created_from = parse_date_bound_ms(&self.filter.created_from, false);
        let created_to = parse_date_bound_ms(&self.filter.created_to, true);

        let mut matched_queries: HashSet<usize> = HashSet::new();
        let mut out: Vec<&'a Account> = store
            .accounts
            .iter()
            .filter(|acc| {
                let trashed = is_account_trashed(acc);
                if self.filter.trash_view != trashed {
                    return false;
                }

                if !self.filter.group_ids.is_empty() {
                    let gids = group_ids_of_account(acc);
                    let want_none = self.filter.group_ids.iter().any(|g| g == "__none__");
                    let hit = (want_none && gids.is_empty())
                        || gids.iter().any(|gid| self.filter.group_ids.contains(gid));
                    if !hit {
                        return false;
                    }
                }

                if !search.is_empty() {
                    let email = acc.email.to_lowercase();
                    let nick = acc.nickname.as_deref().unwrap_or("").to_lowercase();
                    let note = acc.note.as_deref().unwrap_or("").to_lowercase();
                    let hit = match self.filter.search_scope {
                        SearchScope::All => {
                            email.contains(&search)
                                || nick.contains(&search)
                                || note.contains(&search)
                        }
                        SearchScope::Email => email.contains(&search),
                        SearchScope::Nickname => nick.contains(&search),
                        SearchScope::Note => note.contains(&search),
                    };
                    if !hit {
                        return false;
                    }
                }

                if !query_set.is_empty() {
                    let email = acc.email.to_lowercase();
                    let nick = acc.nickname.as_deref().unwrap_or("").to_lowercase();
                    let note = acc.note.as_deref().unwrap_or("").to_lowercase();
                    let mut any = false;
                    for (qi, q) in query_set.iter().enumerate() {
                        if email.contains(q) || nick.contains(q) || note.contains(q) {
                            matched_queries.insert(qi);
                            any = true;
                        }
                    }
                    if !any {
                        return false;
                    }
                }

                if !self.filter.statuses.is_empty() {
                    let hit = self.filter.statuses.iter().any(|st| {
                        if st == "expiring" {
                            is_expiring_sub(acc)
                        } else {
                            acc.status == *st
                        }
                    });
                    if !hit {
                        return false;
                    }
                }

                if !self.filter.subscriptions.is_empty()
                    && !self
                        .filter
                        .subscriptions
                        .iter()
                        .any(|s| s.eq_ignore_ascii_case(&acc.subscription.sub_type))
                {
                    return false;
                }

                if !self.filter.idps.is_empty()
                    && !self
                        .filter
                        .idps
                        .iter()
                        .any(|i| i.eq_ignore_ascii_case(&acc.idp))
                {
                    return false;
                }

                if !self.filter.token_states.is_empty() {
                    let ts = token_state_of(acc, now);
                    if !self.filter.token_states.iter().any(|t| t == ts) {
                        return false;
                    }
                }

                let pct = acc.usage.percent_used * 100.0;
                if let Some(min) = usage_min {
                    if pct < min {
                        return false;
                    }
                }
                if let Some(max) = usage_max {
                    if pct > max {
                        return false;
                    }
                }

                if let Some(min) = credit_min {
                    if acc.usage.current < min {
                        return false;
                    }
                }
                if let Some(max) = credit_max {
                    if acc.usage.current > max {
                        return false;
                    }
                }

                let rem = (acc.usage.limit - acc.usage.current).max(0.0);
                if let Some(min) = rem_min {
                    if rem < min {
                        return false;
                    }
                }
                if let Some(max) = rem_max {
                    if rem > max {
                        return false;
                    }
                }

                if days_min.is_some() || days_max.is_some() {
                    let Some(days) = acc.subscription.days_remaining else {
                        return false;
                    };
                    if let Some(min) = days_min {
                        if (days as f64) < min {
                            return false;
                        }
                    }
                    if let Some(max) = days_max {
                        if (days as f64) > max {
                            return false;
                        }
                    }
                }

                if let Some(from) = created_from {
                    if acc.created_at < from {
                        return false;
                    }
                }
                if let Some(to) = created_to {
                    if acc.created_at > to {
                        return false;
                    }
                }

                true
            })
            .collect();

        out.sort_by(|a, b| {
            let a_active = a.is_active;
            let b_active = b.is_active;
            if a_active != b_active {
                return b_active.cmp(&a_active);
            }
            let a_cli = a.is_active_cli == Some(true);
            let b_cli = b.is_active_cli == Some(true);
            if a_cli != b_cli {
                return b_cli.cmp(&a_cli);
            }

            let ord = match self.sort_key {
                AccountSortKey::CreatedAt => a.created_at.cmp(&b.created_at),
                AccountSortKey::Email => a.email.to_lowercase().cmp(&b.email.to_lowercase()),
                AccountSortKey::Usage => a
                    .usage
                    .percent_used
                    .partial_cmp(&b.usage.percent_used)
                    .unwrap_or(std::cmp::Ordering::Equal),
                AccountSortKey::UsedCredits => a
                    .usage
                    .current
                    .partial_cmp(&b.usage.current)
                    .unwrap_or(std::cmp::Ordering::Equal),
                AccountSortKey::RemainingCredits => {
                    let ra = (a.usage.limit - a.usage.current).max(0.0);
                    let rb = (b.usage.limit - b.usage.current).max(0.0);
                    ra.partial_cmp(&rb).unwrap_or(std::cmp::Ordering::Equal)
                }
                AccountSortKey::Recent30 => {
                    let va = self.recent_usage.get(&a.id).map(|r| r.m30);
                    let vb = self.recent_usage.get(&b.id).map(|r| r.m30);
                    cmp_opt_f64(va, vb, self.sort_dir)
                }
                AccountSortKey::Recent60 => {
                    let va = self.recent_usage.get(&a.id).map(|r| r.m60);
                    let vb = self.recent_usage.get(&b.id).map(|r| r.m60);
                    cmp_opt_f64(va, vb, self.sort_dir)
                }
                AccountSortKey::Reset => {
                    let ra = next_reset_ms(a);
                    let rb = next_reset_ms(b);
                    cmp_opt_i64(ra, rb, self.sort_dir)
                }
                AccountSortKey::Token => {
                    let ta = (a.credentials.expires_at > 0).then_some(a.credentials.expires_at);
                    let tb = (b.credentials.expires_at > 0).then_some(b.credentials.expires_at);
                    cmp_opt_i64(ta, tb, self.sort_dir)
                }
            };

            let directed = if matches!(
                self.sort_key,
                AccountSortKey::Recent30
                    | AccountSortKey::Recent60
                    | AccountSortKey::Reset
                    | AccountSortKey::Token
            ) {
                ord
            } else if self.sort_dir == SortDir::Desc {
                ord.reverse()
            } else {
                ord
            };
            directed.then_with(|| a.id.cmp(&b.id))
        });

        (out, matched_queries.len())
    }

    pub fn show(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        self.consume_bridge();
        self.actions.poll_async();
        self.scheduler_snap = scheduler_snapshot();

        let store = get_account_data_arc();
        let settings = get_settings();
        self.ensure_recent_usage(&store);

        let now = now_ms();
        let (filtered, query_hits) = self.filtered_and_sorted(&store, now);
        let visible_ids: Vec<String> = filtered.iter().map(|a| a.id.clone()).collect();

        // Keep selection valid
        let existing: HashSet<&str> = store.accounts.iter().map(|a| a.id.as_str()).collect();
        self.selected_ids.retain(|id| existing.contains(id.as_str()));

        // Ctrl/Cmd + A selects all visible cards when no TextEdit has focus
        let wants_kb = ui.ctx().egui_wants_keyboard_input();
        let select_all_hotkey = !wants_kb
            && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A));
        if select_all_hotkey && !visible_ids.is_empty() {
            for id in &visible_ids {
                self.selected_ids.insert(id.clone());
            }
        }

        // Row 1: Search & Top Primary Actions
        self.render_header_row(ui, shared, query_hits, &visible_ids);
        ui.add_space(6.0);

        // Row 2: Stats, Filter/Group/Sort/Refresh/Privacy/DisplayMode/Trash, Selection Batch Bar
        self.render_toolbar_row(ui, shared, &settings, &store, &filtered, &visible_ids);

        // Expandable Panels (Filter / Group / Privacy)
        if self.filter_panel_open {
            ui.add_space(6.0);
            self.render_filter_panel(ui, shared.palette);
        }
        if self.group_panel_open {
            ui.add_space(6.0);
            self.render_group_panel(ui, shared, &store);
        }
        if self.privacy_panel_open {
            ui.add_space(6.0);
            self.render_privacy_panel(ui, shared.palette, &settings);
        }

        // Active task banner
        self.render_scheduler_banner(ui, shared);

        ui.add_space(8.0);

        // Main Content Grid / List
        self.render_accounts_content(ui, shared, &settings, &store, &filtered, &visible_ids, now);

        // Overlays (Detail Drawer, SwitchResultModal, KiroToolsCheckModal, Confirm)
        self.actions.show_overlays(ui.ctx(), shared, &settings, &store);
    }

    fn render_header_row(
        &mut self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        query_hits: usize,
        visible_ids: &[String],
    ) {
        let p = shared.palette;
        let avail_w = ui.available_width();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;

            let q_kind = if self.filter.queries.is_empty() {
                BtnKind::Default
            } else {
                BtnKind::Primary
            };
            if ant_button(ui, p, "", q_kind, BtnSize::Middle, Some(Icon::FileSearch))
                .on_hover_text(tr("accounts.batchQuery", "批量查询"))
                .clicked()
            {
                shared.push(UiAction::OpenAccountModal(AccountModalRequest::BatchQuery(
                    self.filter.queries.clone(),
                )));
            }

            const SCOPES: [SearchScope; 4] = [
                SearchScope::All,
                SearchScope::Email,
                SearchScope::Nickname,
                SearchScope::Note,
            ];
            let scope_label_owned: Vec<String> = SCOPES.iter().map(|s| s.label()).collect();
            let scope_labels: Vec<&str> = scope_label_owned.iter().map(String::as_str).collect();
            let hint_owned = self.filter.search_scope.hint();
            let mut scope_idx = SCOPES
                .iter()
                .position(|&s| s == self.filter.search_scope)
                .unwrap_or(0);
            let search_w = (avail_w * 0.36).clamp(260.0, 420.0);
            if ant_search_scope_input(
                ui,
                p,
                "acc_search_scope",
                &mut scope_idx,
                &scope_labels,
                &mut self.filter.search,
                &hint_owned,
                search_w,
            ) {
                self.filter.search_scope = SCOPES[scope_idx];
            }

            if !self.filter.queries.is_empty() {
                let total_q = self.filter.queries.len();
                let _ = ant_tag(
                    ui,
                    p,
                    &format!("批量命中 {query_hits}/{total_q}"),
                    TagColor::Processing,
                );
                if ant_button(ui, p, "清除", BtnKind::Link, BtnSize::Small, None).clicked() {
                    self.filter.queries.clear();
                }
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;

                let export_ids = if !self.selected_ids.is_empty() {
                    self.selected_ids.iter().cloned().collect()
                } else {
                    visible_ids.to_vec()
                };
                let export_lbl = if self.selected_ids.is_empty() {
                    tr("common.export", "导出")
                } else {
                    format!("{} ({})", tr("common.export", "导出"), self.selected_ids.len())
                };
                if ant_button(
                    ui,
                    p,
                    &export_lbl,
                    BtnKind::Default,
                    BtnSize::Middle,
                    Some(Icon::Upload),
                )
                .clicked()
                {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Export(export_ids)));
                }

                let import_resp = ant_select_btn(
                    ui,
                    p,
                    &tr("common.import", "导入"),
                    None,
                    BtnSize::Middle,
                    Some(Icon::Download),
                    false,
                );
                egui::Popup::menu(&import_resp)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        ui.set_min_width(160.0);
                        if ui.button(tr("accounts.importFromFile", "从文件导入")).clicked() {
                            shared.push(UiAction::OpenAccountModal(AccountModalRequest::ImportFile));
                            ui.close();
                        }
                        if ui.button(tr("accounts.importFromJson", "输入 JSON 导入")).clicked() {
                            shared.push(UiAction::OpenAccountModal(AccountModalRequest::ImportText));
                            ui.close();
                        }
                    });

                if ant_button(
                    ui,
                    p,
                    &tr("accounts.addAccount", "添加账号"),
                    BtnKind::Primary,
                    BtnSize::Middle,
                    Some(Icon::Plus),
                )
                .on_hover_text(tr("accounts.addCardSub", "在线登录或粘贴凭证"))
                .clicked()
                {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Add));
                }
            });
        });
    }

    fn render_toolbar_row(
        &mut self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        store: &AccountStoreData,
        filtered: &[&Account],
        visible_ids: &[String],
    ) {
        let p = shared.palette;
        let normal_accounts: Vec<&Account> = store
            .accounts
            .iter()
            .filter(|a| !is_account_trashed(a))
            .collect();
        let trashed_count = store.accounts.len() - normal_accounts.len();
        let active_count = normal_accounts.iter().filter(|a| a.status == "active").count();
        let error_count = normal_accounts
            .iter()
            .filter(|a| matches!(a.status.as_str(), "error" | "banned" | "expired"))
            .count();
        let expiring_count = normal_accounts.iter().filter(|a| is_expiring_sub(a)).count();
        let fc = self.filter.active_filter_count();

        let render_stats = |ui: &mut egui::Ui, filter: &mut AccountFilter| {
            let count_text = if filter.trash_view {
                tr_fmt(
                    "accounts.trashCount",
                    "回收站 {count} 个",
                    &[("count", &filtered.len().to_string())],
                )
            } else if filtered.len() != normal_accounts.len() {
                tr_fmt(
                    "accounts.filteredCount",
                    "显示 {shown} / {total} 个账号",
                    &[
                        ("shown", &filtered.len().to_string()),
                        ("total", &normal_accounts.len().to_string()),
                    ],
                )
            } else {
                tr_fmt(
                    "accounts.totalCount",
                    "共 {count} 个账号",
                    &[("count", &normal_accounts.len().to_string())],
                )
            };
            ui.label(RichText::new(count_text).size(13.0).color(p.text_muted));

            if !filter.trash_view {
                if active_count > 0 {
                    let _ = soft_tag(
                        ui,
                        p,
                        &tr_fmt(
                            "accounts.normalCount",
                            "正常 {count}",
                            &[("count", &active_count.to_string())],
                        ),
                        TagColor::Success,
                        None,
                        false,
                    );
                }
                if error_count > 0 {
                    let _ = soft_tag(
                        ui,
                        p,
                        &tr_fmt(
                            "accounts.errorCount",
                            "异常 {count}",
                            &[("count", &error_count.to_string())],
                        ),
                        TagColor::Error,
                        None,
                        false,
                    );
                }
                if expiring_count > 0 {
                    let is_exp = filter.statuses.iter().any(|s| s == "expiring");
                    let resp = soft_tag(
                        ui,
                        p,
                        &format!("7 天内重置 {expiring_count}"),
                        if is_exp { TagColor::Warning } else { TagColor::Orange },
                        None,
                        true,
                    )
                    .on_hover_text("点击筛选 7 天内即将重置的账号");
                    if resp.clicked() {
                        toggle_vec_item(&mut filter.statuses, "expiring");
                    }
                }
            }
            if fc > 0 {
                if ant_tag(ui, p, &format!("筛选中 {fc} 项 ×"), TagColor::Purple)
                    .on_hover_text("点击清除筛选")
                    .clicked()
                {
                    filter.clear_advanced();
                }
            }
        };

        let avail_w = ui.available_width();
        let wide_enough = avail_w >= 1120.0 || (self.selected_ids.is_empty() && avail_w >= 920.0);

        if wide_enough {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                render_stats(ui, &mut self.filter);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    self.render_meta_controls_rtl(ui, shared, settings, trashed_count, visible_ids, avail_w);
                });
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(5.0, 6.0);
                render_stats(ui, &mut self.filter);
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(5.0, 6.0);
                self.render_meta_controls_ltr(ui, shared, settings, trashed_count, visible_ids);
            });
        }
    }

    fn render_meta_controls_rtl(
        &mut self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        trashed_count: usize,
        visible_ids: &[String],
        avail_w: f32,
    ) {
        let p = shared.palette;
        if !self.selected_ids.is_empty() {
            if ant_button(ui, p, "清空", BtnKind::Link, BtnSize::Small, None).clicked() {
                self.selected_ids.clear();
                self.selection_anchor = None;
            }
            ui.label(
                RichText::new(format!("已选 {}", self.selected_ids.len()))
                    .size(12.5)
                    .color(p.text_muted),
            );
        }

        let sel_vis_count = visible_ids
            .iter()
            .filter(|id| self.selected_ids.contains(*id))
            .count();
        let all_selected = !visible_ids.is_empty() && sel_vis_count == visible_ids.len();
        let some_selected = sel_vis_count > 0 && !all_selected;
        let mut cb_val = all_selected;
        if ant_checkbox_indeterminate(
            ui,
            p,
            &mut cb_val,
            some_selected,
            "全选",
            !visible_ids.is_empty(),
        )
        .changed()
        {
            if cb_val {
                for id in visible_ids {
                    self.selected_ids.insert(id.clone());
                }
            } else {
                for id in visible_ids {
                    self.selected_ids.remove(id);
                }
            }
        }

        ant_vertical_divider(ui, p);

        if !self.selected_ids.is_empty() {
            let sel_vec: Vec<String> = self.selected_ids.iter().cloned().collect();
            let del_lbl = if self.filter.trash_view {
                format!("彻底删除（{}个）", sel_vec.len())
            } else {
                format!("删除（{}个）", sel_vec.len())
            };
            if ant_button(ui, p, &del_lbl, BtnKind::Danger, BtnSize::Small, Some(Icon::Trash))
                .clicked()
            {
                if settings.confirm_before_delete {
                    self.actions.confirm_action = Some(ConfirmAction::DeleteBatch {
                        ids: sel_vec.clone(),
                        permanent: self.filter.trash_view,
                    });
                } else {
                    delete_or_trash_accounts(&sel_vec, self.filter.trash_view);
                    self.selected_ids.clear();
                }
            }

            if self.filter.trash_view {
                if ant_button(
                    ui,
                    p,
                    &format!("移出回收站（{}个）", sel_vec.len()),
                    BtnKind::Default,
                    BtnSize::Small,
                    None,
                )
                .clicked()
                {
                    restore_accounts(&sel_vec);
                    self.selected_ids.clear();
                }
            } else {
                let batch_resp = ant_select_btn(
                    ui,
                    p,
                    &format!("批量操作（{}个）", sel_vec.len()),
                    None,
                    BtnSize::Small,
                    None,
                    false,
                );
                egui::Popup::menu(&batch_resp)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        self.render_batch_menu_items(ui, shared, &sel_vec);
                    });
            }
        }

        if trashed_count > 0 || self.filter.trash_view {
            let trash_lbl = if self.filter.trash_view {
                format!("回收站（{trashed_count}）")
            } else {
                format!("{trashed_count}")
            };
            let kind = if self.filter.trash_view {
                BtnKind::Primary
            } else {
                BtnKind::Default
            };
            if ant_button(ui, p, &trash_lbl, kind, BtnSize::Small, Some(Icon::Trash))
                .on_hover_text(if self.filter.trash_view {
                    "返回列表"
                } else {
                    "回收站"
                })
                .clicked()
            {
                self.filter.trash_view = !self.filter.trash_view;
                self.selected_ids.clear();
                self.selection_anchor = None;
            }
        }

        // DisplayModeSelect
        let cur_mode = settings.account_display_mode.as_str();
        let (mode_lbl, mode_ic) = match cur_mode {
            "compact" => ("紧凑模式", Icon::CompactGrid),
            "list" => ("列表模式", Icon::List),
            _ => ("卡片模式", Icon::Appstore),
        };
        let mode_resp = ant_select_btn(ui, p, mode_lbl, None, BtnSize::Small, Some(mode_ic), false);
        egui::Popup::menu(&mode_resp)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                for (val, label) in [
                    ("card", "卡片模式"),
                    ("compact", "卡片紧凑模式"),
                    ("list", "列表模式"),
                ] {
                    if ui.selectable_label(cur_mode == val, label).clicked() {
                        set_settings(json!({ "accountDisplayMode": val }));
                        ui.close();
                    }
                }
            });

        // PrivacyToggleButton (joined small button group)
        let (priv_toggle, priv_gear) = ant_privacy_button_group(
            ui,
            p,
            settings.privacy_mode,
            self.privacy_panel_open,
            avail_w < 1080.0,
        );
        if priv_toggle {
            set_settings(json!({ "privacyMode": !settings.privacy_mode }));
        }
        if priv_gear {
            self.privacy_panel_open = !self.privacy_panel_open;
            if self.privacy_panel_open {
                self.filter_panel_open = false;
                self.group_panel_open = false;
            }
        }

        // Refresh dropdown
        if !self.filter.trash_view {
            let suffix = if self.selected_ids.is_empty() {
                String::new()
            } else {
                format!("（{}个）", self.selected_ids.len())
            };
            let ref_lbl = if self.scheduler_snap.key_task.running
                || self.scheduler_snap.usage_task.running
            {
                "正在刷新…".to_string()
            } else if avail_w < 1140.0 {
                format!("刷新用量/密钥{suffix}")
            } else {
                format!("刷新密钥/用量/积分{suffix}")
            };
            let ref_resp = ant_select_btn(
                ui,
                p,
                &ref_lbl,
                None,
                BtnSize::Small,
                Some(Icon::Refresh),
                false,
            );
            egui::Popup::menu(&ref_resp)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    let target_ids: Vec<String> = if !self.selected_ids.is_empty() {
                        self.selected_ids.iter().cloned().collect()
                    } else {
                        visible_ids.to_vec()
                    };
                    if ui.button(format!("刷新密钥{suffix}")).clicked() {
                        trigger_batch_refresh(
                            target_ids.clone(),
                            BatchKind::Refresh,
                            self.selected_ids.is_empty(),
                        );
                        ui.close();
                    }
                    if ui.button(format!("刷新用量与积分{suffix}")).clicked() {
                        trigger_batch_refresh(
                            target_ids.clone(),
                            BatchKind::Check,
                            self.selected_ids.is_empty(),
                        );
                        ui.close();
                    }
                    if ui.button(format!("刷新密钥与用量积分{suffix}")).clicked() {
                        trigger_batch_refresh(
                            target_ids,
                            BatchKind::Both,
                            self.selected_ids.is_empty(),
                        );
                        ui.close();
                    }
                });
        }

        ant_vertical_divider(ui, p);

        // Sort menu
        let sort_lbl = format!("{}{}", self.sort_key.label(), self.sort_dir.dir_label());
        let sort_ic = if self.sort_dir == SortDir::Asc {
            Icon::SortAsc
        } else {
            Icon::SortDesc
        };
        let sort_resp = ant_select_btn(ui, p, &sort_lbl, None, BtnSize::Small, Some(sort_ic), false);
        egui::Popup::menu(&sort_resp)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                self.render_sort_menu_items(ui);
            });

        // Group button
        let gc = self.filter.group_ids.len();
        let group_lbl = if gc > 0 {
            format!("分组 ({gc})")
        } else {
            "分组".to_string()
        };
        let group_kind = if self.group_panel_open || gc > 0 {
            BtnKind::Primary
        } else {
            BtnKind::Default
        };
        if ant_button(ui, p, &group_lbl, group_kind, BtnSize::Small, Some(Icon::Appstore)).clicked()
        {
            self.group_panel_open = !self.group_panel_open;
            if self.group_panel_open {
                self.filter_panel_open = false;
                self.privacy_panel_open = false;
            }
        }

        // Filter button
        let fc = self.filter.active_filter_count();
        let filter_lbl = if fc > 0 {
            format!("筛选 ({fc})")
        } else {
            "筛选".to_string()
        };
        let filter_kind = if self.filter_panel_open || fc > 0 {
            BtnKind::Primary
        } else {
            BtnKind::Default
        };
        if ant_button(ui, p, &filter_lbl, filter_kind, BtnSize::Small, Some(Icon::Filter))
            .clicked()
        {
            self.filter_panel_open = !self.filter_panel_open;
            if self.filter_panel_open {
                self.group_panel_open = false;
                self.privacy_panel_open = false;
            }
        }
    }

    fn render_meta_controls_ltr(
        &mut self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        trashed_count: usize,
        visible_ids: &[String],
    ) {
        let p = shared.palette;
        let fc = self.filter.active_filter_count();
        let filter_lbl = if fc > 0 { format!("筛选 ({fc})") } else { "筛选".to_string() };
        let filter_kind = if self.filter_panel_open || fc > 0 { BtnKind::Primary } else { BtnKind::Default };
        if ant_button(ui, p, &filter_lbl, filter_kind, BtnSize::Small, Some(Icon::Filter)).clicked() {
            self.filter_panel_open = !self.filter_panel_open;
            if self.filter_panel_open {
                self.group_panel_open = false;
                self.privacy_panel_open = false;
            }
        }

        let gc = self.filter.group_ids.len();
        let group_lbl = if gc > 0 { format!("分组 ({gc})") } else { "分组".to_string() };
        let group_kind = if self.group_panel_open || gc > 0 { BtnKind::Primary } else { BtnKind::Default };
        if ant_button(ui, p, &group_lbl, group_kind, BtnSize::Small, Some(Icon::Appstore)).clicked() {
            self.group_panel_open = !self.group_panel_open;
            if self.group_panel_open {
                self.filter_panel_open = false;
                self.privacy_panel_open = false;
            }
        }

        let sort_lbl = format!("{}{}", self.sort_key.label(), self.sort_dir.dir_label());
        let sort_ic = if self.sort_dir == SortDir::Asc {
            Icon::SortAsc
        } else {
            Icon::SortDesc
        };
        let sort_resp = ant_select_btn(ui, p, &sort_lbl, None, BtnSize::Small, Some(sort_ic), false);
        egui::Popup::menu(&sort_resp)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                self.render_sort_menu_items(ui);
            });

        ant_vertical_divider(ui, p);

        if !self.filter.trash_view {
            let suffix = if self.selected_ids.is_empty() { String::new() } else { format!("（{}个）", self.selected_ids.len()) };
            let ref_lbl = if self.scheduler_snap.key_task.running || self.scheduler_snap.usage_task.running {
                "正在刷新…".to_string()
            } else {
                format!("刷新密钥/用量/积分{suffix}")
            };
            let ref_resp = ant_select_btn(ui, p, &ref_lbl, None, BtnSize::Small, Some(Icon::Refresh), false);
            egui::Popup::menu(&ref_resp)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    let target_ids: Vec<String> = if !self.selected_ids.is_empty() {
                        self.selected_ids.iter().cloned().collect()
                    } else {
                        visible_ids.to_vec()
                    };
                    if ui.button(format!("刷新密钥{suffix}")).clicked() {
                        trigger_batch_refresh(target_ids.clone(), BatchKind::Refresh, self.selected_ids.is_empty());
                        ui.close();
                    }
                    if ui.button(format!("刷新用量与积分{suffix}")).clicked() {
                        trigger_batch_refresh(target_ids.clone(), BatchKind::Check, self.selected_ids.is_empty());
                        ui.close();
                    }
                    if ui.button(format!("刷新密钥与用量积分{suffix}")).clicked() {
                        trigger_batch_refresh(target_ids, BatchKind::Both, self.selected_ids.is_empty());
                        ui.close();
                    }
                });
        }

        let (priv_toggle, priv_gear) = ant_privacy_button_group(
            ui,
            p,
            settings.privacy_mode,
            self.privacy_panel_open,
            false,
        );
        if priv_toggle {
            set_settings(json!({ "privacyMode": !settings.privacy_mode }));
        }
        if priv_gear {
            self.privacy_panel_open = !self.privacy_panel_open;
            if self.privacy_panel_open {
                self.filter_panel_open = false;
                self.group_panel_open = false;
            }
        }

        let cur_mode = settings.account_display_mode.as_str();
        let (mode_lbl, mode_ic) = match cur_mode {
            "compact" => ("紧凑模式", Icon::CompactGrid),
            "list" => ("列表模式", Icon::List),
            _ => ("卡片模式", Icon::Appstore),
        };
        let mode_resp = ant_select_btn(ui, p, mode_lbl, None, BtnSize::Small, Some(mode_ic), false);
        egui::Popup::menu(&mode_resp)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                for (val, label) in [("card", "卡片模式"), ("compact", "卡片紧凑模式"), ("list", "列表模式")] {
                    if ui.selectable_label(cur_mode == val, label).clicked() {
                        set_settings(json!({ "accountDisplayMode": val }));
                        ui.close();
                    }
                }
            });

        if trashed_count > 0 || self.filter.trash_view {
            let trash_lbl = if self.filter.trash_view { format!("回收站（{trashed_count}）") } else { format!("{trashed_count}") };
            let kind = if self.filter.trash_view { BtnKind::Primary } else { BtnKind::Default };
            if ant_button(ui, p, &trash_lbl, kind, BtnSize::Small, Some(Icon::Trash)).clicked() {
                self.filter.trash_view = !self.filter.trash_view;
                self.selected_ids.clear();
                self.selection_anchor = None;
            }
        }

        if !self.selected_ids.is_empty() {
            let sel_vec: Vec<String> = self.selected_ids.iter().cloned().collect();
            if self.filter.trash_view {
                if ant_button(ui, p, &format!("移出回收站（{}个）", sel_vec.len()), BtnKind::Default, BtnSize::Small, None).clicked() {
                    restore_accounts(&sel_vec);
                    self.selected_ids.clear();
                }
            } else {
                let batch_resp = ant_select_btn(ui, p, &format!("批量操作（{}个）", sel_vec.len()), None, BtnSize::Small, None, false);
                egui::Popup::menu(&batch_resp)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        self.render_batch_menu_items(ui, shared, &sel_vec);
                    });
            }
            let del_lbl = if self.filter.trash_view { format!("彻底删除（{}个）", sel_vec.len()) } else { format!("删除（{}个）", sel_vec.len()) };
            if ant_button(ui, p, &del_lbl, BtnKind::Danger, BtnSize::Small, Some(Icon::Trash)).clicked() {
                if settings.confirm_before_delete {
                    self.actions.confirm_action = Some(ConfirmAction::DeleteBatch {
                        ids: sel_vec.clone(),
                        permanent: self.filter.trash_view,
                    });
                } else {
                    delete_or_trash_accounts(&sel_vec, self.filter.trash_view);
                    self.selected_ids.clear();
                }
            }
        }

        ant_vertical_divider(ui, p);

        let sel_vis_count = visible_ids
            .iter()
            .filter(|id| self.selected_ids.contains(*id))
            .count();
        let all_selected = !visible_ids.is_empty() && sel_vis_count == visible_ids.len();
        let some_selected = sel_vis_count > 0 && !all_selected;
        let mut cb_val = all_selected;
        if ant_checkbox_indeterminate(
            ui,
            p,
            &mut cb_val,
            some_selected,
            "全选",
            !visible_ids.is_empty(),
        )
        .changed()
        {
            if cb_val {
                for id in visible_ids {
                    self.selected_ids.insert(id.clone());
                }
            } else {
                for id in visible_ids {
                    self.selected_ids.remove(id);
                }
            }
        }
        if !self.selected_ids.is_empty() {
            ui.label(RichText::new(format!("已选 {}", self.selected_ids.len())).size(12.5).color(p.text_muted));
            if ant_button(ui, p, "清空", BtnKind::Link, BtnSize::Small, None).clicked() {
                self.selected_ids.clear();
                self.selection_anchor = None;
            }
        }
    }

    fn render_sort_menu_items(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(210.0);
        for &k in AccountSortKey::ALL {
            let selected = self.sort_key == k;
            ui.horizontal(|ui| {
                if ui.selectable_label(selected, k.label()).clicked() {
                    if selected {
                        self.sort_dir.toggle();
                    } else {
                        self.sort_key = k;
                        self.sort_dir = SortDir::Desc;
                    }
                    ui.close();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .selectable_label(selected && self.sort_dir == SortDir::Asc, "升序")
                        .clicked()
                    {
                        self.sort_key = k;
                        self.sort_dir = SortDir::Asc;
                        ui.close();
                    }
                    if ui
                        .selectable_label(selected && self.sort_dir == SortDir::Desc, "降序")
                        .clicked()
                    {
                        self.sort_key = k;
                        self.sort_dir = SortDir::Desc;
                        ui.close();
                    }
                });
            });
        }
    }

    fn render_batch_menu_items(
        &self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        sel_vec: &[String],
    ) {
        if ui.button("批量设置备注").clicked() {
            shared.push(UiAction::OpenAccountModal(AccountModalRequest::BatchNote(sel_vec.to_vec())));
            ui.close();
        }
        if ui.button("批量设置分组").clicked() {
            shared.push(UiAction::OpenAccountModal(AccountModalRequest::GroupPicker(sel_vec.to_vec())));
            ui.close();
        }
        if ui.button("批量生成 API Key").clicked() {
            shared.push(UiAction::OpenAccountModal(AccountModalRequest::BatchCreateApiKey(sel_vec.to_vec())));
            ui.close();
        }
        if ui.button("批量生成订阅链接").clicked() {
            shared.push(UiAction::OpenAccountModal(AccountModalRequest::BatchSubscription(sel_vec.to_vec())));
            ui.close();
        }
        if ui.button("批量获取模型").clicked() {
            shared.push(UiAction::OpenAccountModal(AccountModalRequest::BatchModels(sel_vec.to_vec())));
            ui.close();
        }
        ui.separator();
        if ui.button("导出所选").clicked() {
            shared.push(UiAction::OpenAccountModal(AccountModalRequest::Export(sel_vec.to_vec())));
            ui.close();
        }
    }

    fn render_filter_panel(&mut self, ui: &mut egui::Ui, p: &ThemePalette) {
        section_card(ui, p, |ui| {
            ui.horizontal(|ui| {
                ui.label(strong("筛选条件", 14.0).color(p.text_primary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ant_button(ui, p, "关闭", BtnKind::Link, BtnSize::Small, None).clicked() {
                        self.filter_panel_open = false;
                    }
                    if ant_button(ui, p, "重置筛选", BtnKind::Link, BtnSize::Small, None).clicked() {
                        self.filter.clear_advanced();
                    }
                });
            });
            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("订阅").size(13.0).color(p.text_muted));
                for s in ["Free", "Pro", "Pro+", "Power", "Enterprise"] {
                    let on = self.filter.subscriptions.iter().any(|x| x == s);
                    if chip_toggle(ui, p, s, on).clicked() {
                        toggle_vec_item(&mut self.filter.subscriptions, s);
                    }
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("状态").size(13.0).color(p.text_muted));
                for (val, lbl) in [
                    ("active", "正常"),
                    ("expiring", "即将过期"),
                    ("error", "异常"),
                    ("banned", "已封禁"),
                    ("expired", "已过期"),
                    ("unknown", "未检查"),
                ] {
                    let on = self.filter.statuses.iter().any(|s| s == val);
                    if chip_toggle(ui, p, lbl, on).clicked() {
                        toggle_vec_item(&mut self.filter.statuses, val);
                    }
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("登录方式").size(13.0).color(p.text_muted));
                for (val, lbl) in [
                    ("BuilderId", "Builder ID"),
                    ("Google", "Google"),
                    ("Github", "GitHub"),
                    ("Enterprise", "Enterprise"),
                ] {
                    let on = self.filter.idps.iter().any(|x| x == val);
                    if chip_toggle(ui, p, lbl, on).clicked() {
                        toggle_vec_item(&mut self.filter.idps, val);
                    }
                }
                ui.separator();
                ui.label(RichText::new("Token 状态").size(13.0).color(p.text_muted));
                for (val, lbl) in [("valid", "有效"), ("expiring", "临期"), ("expired", "已过期")] {
                    let on = self.filter.token_states.iter().any(|x| x == val);
                    if chip_toggle(ui, p, lbl, on).clicked() {
                        toggle_vec_item(&mut self.filter.token_states, val);
                    }
                }
            });

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                range_inputs(ui, p, "使用量 (%)", &mut self.filter.usage_min, &mut self.filter.usage_max);
                range_inputs(ui, p, "总积分", &mut self.filter.credit_min, &mut self.filter.credit_max);
                range_inputs(ui, p, "剩余积分", &mut self.filter.remaining_min, &mut self.filter.remaining_max);
                range_inputs(ui, p, "重置剩余 (天)", &mut self.filter.days_remaining_min, &mut self.filter.days_remaining_max);
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("导入时间 (YYYY-MM-DD):").size(12.5).color(p.text_muted));
                ui.add(egui::TextEdit::singleline(&mut self.filter.created_from).desired_width(96.0).hint_text("起始"));
                ui.label("-");
                ui.add(egui::TextEdit::singleline(&mut self.filter.created_to).desired_width(96.0).hint_text("结束"));
            });
        });
    }

    fn render_group_panel(
        &mut self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        store: &AccountStoreData,
    ) {
        let p = shared.palette;
        let groups: Vec<&AccountGroup> = store.groups.as_deref().unwrap_or(&[]).iter().collect();
        let active_accounts: Vec<&Account> = store
            .accounts
            .iter()
            .filter(|a| !is_account_trashed(a))
            .collect();
        let ungrouped_count = active_accounts
            .iter()
            .filter(|a| group_ids_of_account(a).is_empty())
            .count();

        section_card(ui, p, |ui| {
            ui.horizontal(|ui| {
                ui.label(strong("分组", 14.0).color(p.text_primary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ant_button(ui, p, "关闭", BtnKind::Link, BtnSize::Small, None).clicked() {
                        self.group_panel_open = false;
                    }
                    if ant_button(ui, p, "管理", BtnKind::Link, BtnSize::Small, Some(Icon::Settings)).clicked() {
                        shared.push(UiAction::OpenAccountModal(AccountModalRequest::GroupManage));
                    }
                    if !self.filter.group_ids.is_empty()
                        && ant_button(ui, p, "清除分组筛选", BtnKind::Link, BtnSize::Small, None).clicked()
                    {
                        self.filter.group_ids.clear();
                    }
                });
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let all_on = self.filter.group_ids.is_empty();
                if chip_toggle(ui, p, &format!("全部 ({})", active_accounts.len()), all_on).clicked() {
                    self.filter.group_ids.clear();
                }
                let none_on = self.filter.group_ids.iter().any(|g| g == "__none__");
                if chip_toggle(ui, p, &format!("未分组 ({ungrouped_count})"), none_on).clicked() {
                    toggle_vec_item(&mut self.filter.group_ids, "__none__");
                }
                for g in groups {
                    let count = active_accounts
                        .iter()
                        .filter(|a| group_ids_of_account(a).iter().any(|id| id == &g.id))
                        .count();
                    let on = self.filter.group_ids.iter().any(|id| id == &g.id);
                    if chip_toggle(ui, p, &format!("{} ({count})", g.name), on).clicked() {
                        toggle_vec_item(&mut self.filter.group_ids, &g.id);
                    }
                }
            });
        });
    }

    fn render_privacy_panel(
        &mut self,
        ui: &mut egui::Ui,
        p: &ThemePalette,
        settings: &AppSettings,
    ) {
        section_card(ui, p, |ui| {
            ui.horizontal(|ui| {
                let mut priv_on = settings.privacy_mode;
                if ant_switch_sized(ui, p, &mut priv_on, BtnSize::Small).changed() {
                    set_settings(json!({ "privacyMode": priv_on }));
                }
                ui.label(strong("隐私打码内容", 14.0).color(p.text_primary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ant_button(ui, p, "关闭", BtnKind::Link, BtnSize::Small, None).clicked() {
                        self.privacy_panel_open = false;
                    }
                });
            });
            ui.add_space(6.0);
            let mut fields = if settings.account_privacy_fields.is_empty() {
                vec!["email".into(), "nickname".into(), "note".into()]
            } else {
                settings.account_privacy_fields.clone()
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("遮罩字段:").size(12.5).color(p.text_muted));
                let mut changed = false;
                for (key, lbl, locked) in [
                    ("email", "邮箱（始终打码）", true),
                    ("nickname", "昵称", false),
                    ("note", "备注", false),
                    ("group", "分组名", false),
                ] {
                    let mut on = locked || fields.iter().any(|f| f == key);
                    if ui.add_enabled(!locked, egui::Checkbox::new(&mut on, lbl)).changed() {
                        changed = true;
                        if on && !fields.iter().any(|f| f == key) {
                            fields.push(key.to_string());
                        } else if !on {
                            fields.retain(|f| f != key);
                        }
                    }
                }
                if changed {
                    set_settings(json!({ "accountPrivacyFields": fields }));
                }
            });
        });
    }

    fn render_scheduler_banner(&self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let p = shared.palette;
        for (lane, task) in [
            (AccountLane::Key, &self.scheduler_snap.key_task),
            (AccountLane::Usage, &self.scheduler_snap.usage_task),
        ] {
            if !task.running {
                continue;
            }
            ui.add_space(6.0);
            Frame::new()
                .fill(p.primary_bg)
                .stroke(Stroke::new(1.0, p.primary_border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(12, 7))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(format!("{} ({}/{})", task.label, task.done, task.total))
                                .size(13.0)
                                .color(p.text_primary),
                        );
                        if let Some(lid) = &task.log_id {
                            if ant_button(
                                ui,
                                p,
                                &tr("common.details", "详情"),
                                BtnKind::Link,
                                BtnSize::Small,
                                None,
                            )
                            .clicked()
                            {
                                shared.push(UiAction::OpenRefreshDetail { log_id: lid.clone() });
                            }
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ant_button(
                                ui,
                                p,
                                &if task.aborting {
                                    tr("accountTasks.aborting", "正在终止…")
                                } else {
                                    tr("accountTasks.abort", "中止")
                                },
                                BtnKind::Danger,
                                BtnSize::Small,
                                None,
                            )
                            .clicked()
                            {
                                cancel_task(lane);
                            }
                        });
                    });
                });
        }
    }

    fn render_accounts_content(
        &mut self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        store: &AccountStoreData,
        filtered: &[&Account],
        visible_ids: &[String],
        now: i64,
    ) {
        let p = shared.palette;
        if store.accounts.is_empty() {
            section_card(ui, p, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(32.0);
                    ui.label(RichText::new("还没有账号，先添加或导入吧").size(14.5).color(p.text_muted));
                    ui.add_space(12.0);
                    if ant_button(ui, p, "添加账号", BtnKind::Primary, BtnSize::Middle, Some(Icon::Plus)).clicked() {
                        shared.push(UiAction::OpenAccountModal(AccountModalRequest::Add));
                    }
                    ui.add_space(32.0);
                });
            });
            return;
        }

        if filtered.is_empty() && self.filter.trash_view {
            section_card(ui, p, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(32.0);
                    ui.label(RichText::new("回收站是空的").size(14.5).color(p.text_muted));
                    ui.add_space(12.0);
                    if ant_button(ui, p, "返回账号列表", BtnKind::Default, BtnSize::Middle, None).clicked() {
                        self.filter.trash_view = false;
                        self.selected_ids.clear();
                    }
                    ui.add_space(32.0);
                });
            });
            return;
        }

        let mode = settings.account_display_mode.as_str();
        if self.cached_row_mode != mode || self.cached_row_height <= 0.0 {
            self.cached_row_mode = mode.to_string();
            self.cached_row_height = match mode {
                "compact" => 190.0,
                "list" => 68.0,
                _ => 295.0,
            };
        }
        let shift_held = ui.ctx().input(|i| i.modifiers.shift);
        let groups = store.groups.as_deref().unwrap_or(&[]);

        let clip = ui.clip_rect();
        let vis_top = clip.top() - 360.0;
        let vis_bottom = clip.bottom() + 360.0;
        ui.spacing_mut().item_spacing.y = 0.0;

        if mode == "list" {
            let est_h = self.cached_row_height.max(54.0);
            for acc in filtered {
                let row_top = ui.cursor().top();
                if row_top > vis_bottom || row_top + est_h < vis_top {
                    ui.allocate_space(Vec2::new(ui.available_width().max(1.0), est_h));
                } else {
                    let _ = self.render_account_row_or_card(
                        ui,
                        shared,
                        settings,
                        groups,
                        acc,
                        visible_ids,
                        shift_held,
                        now,
                        "list",
                        0.0,
                    );
                    let measured = ui.cursor().top() - row_top;
                    if acc
                        .last_error
                        .as_deref()
                        .map_or(true, |s| s.trim().is_empty())
                        && measured > 40.0
                    {
                        self.cached_row_height = measured;
                    }
                }
                ui.add_space(8.0);
            }
            if !self.filter.trash_view {
                self.render_add_card(ui, shared, true, 0.0);
            }
            if !self.filter.trash_view && filtered.is_empty() {
                ui.add_space(10.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("没有匹配筛选条件的账号").size(13.0).color(p.text_muted));
                });
            }
            return;
        }

        let min_col_w = 320.0;
        let gap = 14.0;
        let row_gap = 12.0;
        let avail_w = ui.available_width().max(260.0);
        let cols = ((avail_w + gap) / (min_col_w + gap)).floor().max(1.0) as usize;
        let col_w = ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).max(240.0);

        let total_items = filtered.len() + if self.filter.trash_view { 0 } else { 1 };
        let rows = total_items.div_ceil(cols);
        let est_h = self.cached_row_height.max(140.0);

        for r in 0..rows {
            let row_top = ui.cursor().top();
            if row_top > vis_bottom || row_top + est_h < vis_top {
                ui.allocate_space(Vec2::new(avail_w, est_h));
            } else {
                let mut clean_row = false;
                let mut has_error = false;
                for c in 0..cols {
                    let idx = r * cols + c;
                    if idx < filtered.len() {
                        clean_row = true;
                        if filtered[idx]
                            .last_error
                            .as_deref()
                            .is_some_and(|s| !s.trim().is_empty())
                        {
                            has_error = true;
                        }
                    }
                }
                let foot_extra = if mode != "compact" { 48.0 } else { 44.0 };
                let row_h_id = ui.make_persistent_id((
                    "acc_row_body_h",
                    mode,
                    r,
                    cols,
                    (col_w / 12.0).round() as i32,
                ));
                let row_body_min_h: f32 = ui.data(|d| d.get_temp(row_h_id)).unwrap_or(0.0);
                let add_card_min_h = if row_body_min_h > 0.0 {
                    row_body_min_h + foot_extra
                } else if mode == "compact" {
                    174.0
                } else {
                    246.0
                };
                let mut row_max_body_h = 0.0f32;
                let row_resp = ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for c in 0..cols {
                        let idx = r * cols + c;
                        if idx < filtered.len() {
                            let acc = filtered[idx];
                            ui.allocate_ui_with_layout(
                                Vec2::new(col_w, 0.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_width(col_w);
                                    let bh = self.render_account_row_or_card(
                                        ui,
                                        shared,
                                        settings,
                                        groups,
                                        acc,
                                        visible_ids,
                                        shift_held,
                                        now,
                                        mode,
                                        row_body_min_h,
                                    );
                                    row_max_body_h = row_max_body_h.max(bh);
                                },
                            );
                        } else if idx == filtered.len() && !self.filter.trash_view {
                            ui.allocate_ui_with_layout(
                                Vec2::new(col_w, 0.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_width(col_w);
                                    self.render_add_card(ui, shared, false, add_card_min_h);
                                },
                            );
                        }
                    }
                });
                if row_max_body_h > 0.0 {
                    ui.data_mut(|d| d.insert_temp(row_h_id, row_max_body_h));
                }
                let measured = row_resp.response.rect.height();
                if clean_row && !has_error && measured > 100.0 {
                    self.cached_row_height = measured;
                }
            }
            ui.add_space(row_gap);
        }

        if !self.filter.trash_view && filtered.is_empty() {
            ui.add_space(6.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("没有匹配筛选条件的账号").size(13.0).color(p.text_muted));
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_account_row_or_card(
        &mut self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        groups: &[AccountGroup],
        acc: &Account,
        visible_ids: &[String],
        shift_held: bool,
        _now: i64,
        mode: &str,
        row_body_min_h: f32,
    ) -> f32 {
        let p = shared.palette;
        let is_selected = self.selected_ids.contains(&acc.id);
        let busy = self.actions.busy_ids.contains(&acc.id);
        let trashed = is_account_trashed(acc);
        let in_use = acc.is_active || acc.is_active_cli == Some(true);

        let card_id = ui.make_persistent_id(("acc_card", &acc.id));
        let card_hovered = ui.ctx().read_response(card_id).is_some_and(|r| r.hovered());
        let border_col = if is_selected {
            p.primary
        } else if acc.is_active {
            p.success
        } else if acc.is_active_cli == Some(true) {
            p.info
        } else {
            p.border
        };
        let stroke_w = if is_selected || acc.is_active || acc.is_active_cli == Some(true) {
            1.5
        } else {
            1.0
        };
        let shadow = if card_hovered && mode != "list" {
            hover_shadow(p)
        } else {
            Shadow::NONE
        };

        let mut child_interacted = false;

        let margin = if mode == "list" {
            Margin::symmetric(14, 10)
        } else if mode == "compact" {
            Margin { left: 15, right: 15, top: 13, bottom: 9 }
        } else {
            Margin { left: 15, right: 15, top: 13, bottom: 9 }
        };

        let mut body_h = 0.0f32;
        let card_frame = Frame::new()
            .fill(p.bg_card)
            .stroke(Stroke::new(stroke_w, border_col))
            .corner_radius(CornerRadius::same(14))
            .shadow(shadow)
            .inner_margin(margin)
            .show(ui, |ui| {
                let content_top = ui.cursor().top();
                let (st_text, _) = status_badge(&acc.status);
                let (sub_text, _) =
                    subscription_badge(&acc.subscription.sub_type, acc.subscription.title.as_deref());
                let (idp_text, _) = idp_badge(&acc.idp);
                let (tok_text, tok_warn) = token_life_compact(acc.credentials.expires_at);
                let raw_pct = (acc.usage.percent_used * 100.0).clamp(0.0, 100.0);
                let pct_text = format_percent_text(raw_pct);
                let u_col = usage_color(acc.usage.percent_used);

                let email_shown = account_display_email(acc, settings);
                let nick_shown = display_name_for_card(acc, settings);
                let note_shown = account_display_note(acc, settings);
                let updated_at = format_checked_at(acc.last_checked_at);

                if mode == "list" {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    let avail = ui.available_width().max(480.0);
                    let col1_w = (avail * 0.31).clamp(240.0, 380.0);
                    let col3_w = (avail * 0.23).clamp(210.0, 320.0);
                    let col4_w = 275.0;
                    let gap_x = 14.0;
                    let col2_w = (avail - col1_w - col3_w - col4_w - gap_x * 3.0).max(120.0);

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap_x;

                        // Col 1: Checkbox + Identity + Status/Active tags
                        ui.allocate_ui_with_layout(Vec2::new(col1_w, 0.0), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(col1_w);
                            child_interacted |= self.render_card_head(
                                ui,
                                p,
                                acc,
                                &email_shown,
                                &nick_shown,
                                &note_shown,
                                st_text,
                                is_selected,
                                busy,
                                shift_held,
                                visible_ids,
                                settings,
                            );
                        });

                        // Col 2: Tag row (sub + idp + groups)
                        ui.allocate_ui_with_layout(Vec2::new(col2_w, 0.0), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(col2_w);
                            child_interacted |= render_card_tag_row(
                                ui,
                                p,
                                shared,
                                acc,
                                &sub_text,
                                idp_text,
                                groups,
                                settings,
                            );
                        });

                        // Col 3: Usage block (compact 2-row)
                        ui.allocate_ui_with_layout(Vec2::new(col3_w, 0.0), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(col3_w);
                            child_interacted |= render_card_usage_block(
                                ui,
                                p,
                                shared,
                                acc,
                                raw_pct,
                                &pct_text,
                                u_col,
                                &updated_at,
                                settings.usage_precision,
                                "list",
                            );
                        });

                        // Col 4: Token + Compact Icon Buttons
                        ui.allocate_ui_with_layout(Vec2::new(col4_w, 0.0), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(col4_w);
                            child_interacted |= self.render_card_foot(
                                ui,
                                p,
                                shared,
                                settings,
                                acc,
                                &tok_text,
                                tok_warn,
                                in_use,
                                busy,
                                trashed,
                                false,
                            );
                        });
                    });

                    if let Some(err) = acc.last_error.as_deref().filter(|s| !s.trim().is_empty()) {
                        ui.add_space(6.0);
                        render_card_error_line(ui, p, err);
                    }
                    return;
                }

                // Card & Compact modes
                ui.spacing_mut().item_spacing.y = if mode == "compact" { 7.0 } else { 9.0 };

                child_interacted |= self.render_card_head(
                    ui,
                    p,
                    acc,
                    &email_shown,
                    &nick_shown,
                    &note_shown,
                    st_text,
                    is_selected,
                    busy,
                    shift_held,
                    visible_ids,
                    settings,
                );

                ui.spacing_mut().interact_size.y = 18.0;

                child_interacted |= render_card_tag_row(
                    ui,
                    p,
                    shared,
                    acc,
                    &sub_text,
                    idp_text,
                    groups,
                    settings,
                );

                child_interacted |= render_card_usage_block(
                    ui,
                    p,
                    shared,
                    acc,
                    raw_pct,
                    &pct_text,
                    u_col,
                    &updated_at,
                    settings.usage_precision,
                    mode,
                );

                if mode == "card" {
                    render_card_quota_block(ui, p, acc, settings.usage_precision);
                }

                if let Some(err) = acc.last_error.as_deref().filter(|s| !s.trim().is_empty()) {
                    render_card_error_line(ui, p, err);
                }

                body_h = (ui.cursor().top() - content_top).max(0.0);
                if row_body_min_h > body_h {
                    ui.add_space(row_body_min_h - body_h);
                }

                child_interacted |= self.render_card_foot(
                    ui,
                    p,
                    shared,
                    settings,
                    acc,
                    &tok_text,
                    tok_warn,
                    in_use,
                    busy,
                    trashed,
                    mode != "compact",
                );
            });

        let card_rect = card_frame.response.rect;
        let hover_resp = ui.interact(card_rect, card_id, Sense::hover());
        let bg_clicked = hover_resp.hovered()
            && !child_interacted
            && ui.input(|i| i.pointer.primary_clicked());
        if bg_clicked {
            self.handle_selection_click(&acc.id, !is_selected, shift_held, visible_ids);
        }

        // Right-click context menu
        let menu_ids: Vec<String> = if is_selected && self.selected_ids.len() > 1 {
            self.selected_ids.iter().cloned().collect()
        } else {
            vec![acc.id.clone()]
        };
        hover_resp.context_menu(|ui| {
            if trashed {
                if ui.button(format!("还原 ({})", menu_ids.len())).clicked() {
                    restore_accounts(&menu_ids);
                    ui.close();
                }
                if ui
                    .button(RichText::new(format!("彻底删除 ({})", menu_ids.len())).color(p.danger))
                    .clicked()
                {
                    if settings.confirm_before_delete {
                        self.actions.confirm_action = Some(ConfirmAction::DeleteBatch {
                            ids: menu_ids,
                            permanent: true,
                        });
                    } else {
                        delete_or_trash_accounts(&menu_ids, true);
                    }
                    ui.close();
                }
            } else if menu_ids.len() > 1 {
                ui.label(RichText::new(format!("批量操作 ({} 个账号)", menu_ids.len())).small().color(p.text_muted));
                ui.separator();
                if ui.button("刷新选中用量").clicked() {
                    trigger_batch_refresh(menu_ids.clone(), BatchKind::Check, false);
                    ui.close();
                }
                if ui.button("刷新选中 Token").clicked() {
                    trigger_batch_refresh(menu_ids.clone(), BatchKind::Refresh, false);
                    ui.close();
                }
                if ui.button("设置分组").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::GroupPicker(menu_ids.clone())));
                    ui.close();
                }
                if ui.button("批量修改备注").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::BatchNote(menu_ids.clone())));
                    ui.close();
                }
                if ui.button("批量生成 API Key").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::BatchCreateApiKey(menu_ids.clone())));
                    ui.close();
                }
                if ui.button("批量生成订阅链接").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::BatchSubscription(menu_ids.clone())));
                    ui.close();
                }
                if ui.button("批量获取模型").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::BatchModels(menu_ids.clone())));
                    ui.close();
                }
                if ui.button("导出所选").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Export(menu_ids.clone())));
                    ui.close();
                }
                ui.separator();
                if ui.button(RichText::new("批量移入回收站").color(p.danger)).clicked() {
                    if settings.confirm_before_delete {
                        self.actions.confirm_action = Some(ConfirmAction::DeleteBatch {
                            ids: menu_ids,
                            permanent: false,
                        });
                    } else {
                        delete_or_trash_accounts(&menu_ids, false);
                    }
                    ui.close();
                }
            } else {
                if ui.button("查看详情").clicked() {
                    self.actions.open_detail(acc.id.clone());
                    ui.close();
                }
                if ui.button("登录 Kiro IDE").clicked() {
                    self.actions.trigger_switch_ide(acc);
                    ui.close();
                }
                if ui.button("登录 Kiro CLI").clicked() {
                    self.actions.trigger_cli_or_all_with_check(acc, KiroToolsMode::Cli);
                    ui.close();
                }
                if ui.button("同时登录 IDE & CLI").clicked() {
                    self.actions.trigger_cli_or_all_with_check(acc, KiroToolsMode::All);
                    ui.close();
                }
                ui.separator();
                if ui.button("刷新用量").clicked() {
                    self.actions.trigger_refresh_single(acc.id.clone(), BatchKind::Check);
                    ui.close();
                }
                if ui.button("刷新 Token").clicked() {
                    self.actions.trigger_refresh_single(acc.id.clone(), BatchKind::Refresh);
                    ui.close();
                }
                if ui.button("复制 OIDC JSON").clicked() {
                    copy_oidc_json(acc);
                    ui.close();
                }
                if ui.button("对话测活").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Test(acc.id.clone())));
                    ui.close();
                }
                if ui.button("模型列表").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::ModelList(acc.id.clone())));
                    ui.close();
                }
                if ui.button("订阅管理").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Subscription(acc.id.clone())));
                    ui.close();
                }
                if ui.button("设置分组").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::GroupPicker(vec![acc.id.clone()])));
                    ui.close();
                }
                if ui.button("编辑账号").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Edit(acc.id.clone())));
                    ui.close();
                }
                if ui.button("导出账号").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Export(vec![acc.id.clone()])));
                    ui.close();
                }
                ui.separator();
                if ui.button(RichText::new("移入回收站").color(p.danger)).clicked() {
                    if settings.confirm_before_delete {
                        self.actions.confirm_action = Some(ConfirmAction::DeleteSingle {
                            id: acc.id.clone(),
                            permanent: false,
                        });
                    } else {
                        delete_or_trash_accounts(&[acc.id.clone()], false);
                    }
                    ui.close();
                }
            }
        });
        body_h
    }

    #[allow(clippy::too_many_arguments)]
    fn render_card_head(
        &mut self,
        ui: &mut egui::Ui,
        p: &ThemePalette,
        acc: &Account,
        email_shown: &str,
        nick_shown: &str,
        note_shown: &str,
        st_text: &str,
        is_selected: bool,
        busy: bool,
        shift_held: bool,
        visible_ids: &[String],
        settings: &AppSettings,
    ) -> bool {
        let mut interacted = false;
        let inner_w = ui.available_width();
        let st_w = ant_tag_width(ui, st_text, false);
        let ide_w = if acc.is_active {
            ant_tag_width(ui, "IDE 使用中", false) + 4.0
        } else {
            0.0
        };
        let cli_w = if acc.is_active_cli == Some(true) {
            ant_tag_width(ui, "CLI 使用中", false) + 4.0
        } else {
            0.0
        };
        let spin_w = if busy { 20.0 } else { 0.0 };
        let tags_w = st_w + ide_w + cli_w + spin_w;
        let cb_w = 16.0;
        let gaps = 18.0;
        let id_w = (inner_w - cb_w - tags_w - gaps).max(48.0);

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;

            let mut checked = is_selected;
            let cb_resp = ant_checkbox(ui, p, &mut checked, "");
            if cb_resp.changed() {
                self.handle_selection_click(&acc.id, checked, shift_held, visible_ids);
                interacted = true;
            }
            if cb_resp.clicked() {
                interacted = true;
            }

            let id_resp = ui.allocate_ui_with_layout(
                Vec2::new(id_w, 0.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_max_width(id_w);
                    ui.spacing_mut().item_spacing.y = 1.0;

                    let email_id = ui.make_persistent_id(("card_email", &acc.id));
                    let email_hovered = ui.ctx().read_response(email_id).is_some_and(|r| r.hovered());
                    let email_col = if email_hovered { p.primary } else { p.text_primary };
                    let mut email_lbl = ui.add(
                        egui::Label::new(strong(email_shown, 13.5).color(email_col))
                            .truncate()
                            .sense(Sense::click()),
                    );
                    if !privacy_enabled_for(settings, "email") {
                        email_lbl = email_lbl.on_hover_text(&acc.email);
                    }
                    if email_lbl.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if email_lbl.clicked() {
                        self.actions.open_detail(acc.id.clone());
                        interacted = true;
                    }

                    ui.add(
                        egui::Label::new(RichText::new(nick_shown).size(12.0).color(p.text_muted))
                            .truncate(),
                    );

                    let note_line = if note_shown.is_empty() {
                        "备注：-".to_string()
                    } else {
                        format!("备注：{note_shown}")
                    };
                    let mut note_lbl = ui.add(
                        egui::Label::new(RichText::new(&note_line).size(12.0).color(p.text_muted))
                            .truncate(),
                    );
                    if !note_shown.is_empty() && !privacy_enabled_for(settings, "note") {
                        note_lbl = note_lbl.on_hover_text(note_shown);
                    }
                    let _ = note_lbl;
                },
            );
            let _ = ui.interact(id_resp.response.rect, ui.make_persistent_id(("card_email", &acc.id)), Sense::hover());

            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let _ = ant_tag(ui, p, st_text, status_tag_color(&acc.status));
                if acc.is_active_cli == Some(true) {
                    let _ = ant_tag(ui, p, "CLI 使用中", TagColor::Processing);
                }
                if acc.is_active {
                    let _ = ant_tag(ui, p, "IDE 使用中", TagColor::Success);
                }
                if busy {
                    ui.spinner();
                }
            });
        });

        interacted
    }

    #[allow(clippy::too_many_arguments)]
    fn render_card_foot(
        &mut self,
        ui: &mut egui::Ui,
        p: &ThemePalette,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        acc: &Account,
        tok_text: &str,
        tok_warn: bool,
        in_use: bool,
        busy: bool,
        trashed: bool,
        top_border: bool,
    ) -> bool {
        let mut interacted = false;
        if top_border {
            let (sep_rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
            ui.painter().line_segment(
                [sep_rect.left_center(), sep_rect.right_center()],
                Stroke::new(1.0, p.border_secondary),
            );
            ui.add_space(2.0);
        }

        ui.horizontal(|ui| {
            ui.spacing_mut().interact_size.y = 22.0;
            ui.spacing_mut().item_spacing.x = 4.0;
            let tok_col = if tok_warn { p.warning } else { p.text_muted };
            let (ir, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
            paint_icon(ui.painter(), ir, Icon::Clock, tok_col);
            ui.label(RichText::new(format!("Token {tok_text}")).size(11.5).color(tok_col));

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if trashed {
                    if ant_button(ui, p, "彻底删除", BtnKind::Danger, BtnSize::Small, None).clicked() {
                        interacted = true;
                        if settings.confirm_before_delete {
                            self.actions.confirm_action = Some(ConfirmAction::DeleteSingle {
                                id: acc.id.clone(),
                                permanent: true,
                            });
                        } else {
                            delete_or_trash_accounts(&[acc.id.clone()], true);
                        }
                    }
                    ui.add_space(4.0);
                    if ant_button(ui, p, "还原", BtnKind::Default, BtnSize::Small, None).clicked() {
                        interacted = true;
                        restore_accounts(&[acc.id.clone()]);
                    }
                    return;
                }

                // 8 compact icon buttons (ordered RTL: Delete, Edit, Portal, Key, Test, Copy, Refresh, Login)
                if compact_icon_btn(ui, p, Icon::Trash, Some(p.danger), "删除", !busy).clicked() {
                    interacted = true;
                    if settings.confirm_before_delete {
                        self.actions.confirm_action = Some(ConfirmAction::DeleteSingle {
                            id: acc.id.clone(),
                            permanent: false,
                        });
                    } else {
                        delete_or_trash_accounts(&[acc.id.clone()], false);
                    }
                }
                if compact_icon_btn(ui, p, Icon::Edit, None, "编辑", !busy).clicked() {
                    interacted = true;
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Edit(acc.id.clone())));
                }
                if compact_icon_btn(ui, p, Icon::Globe, None, "前往 Kiro.dev 官网", !busy).clicked() {
                    interacted = true;
                    self.actions.trigger_portal(acc.clone());
                }
                if compact_icon_btn(ui, p, Icon::Key, None, "API Key 管理", !busy).clicked() {
                    interacted = true;
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::CreateApiKey(acc.id.clone())));
                }
                if compact_icon_btn(ui, p, Icon::Zap, None, "测活（发一次真实对话）", !busy).clicked() {
                    interacted = true;
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Test(acc.id.clone())));
                }
                if compact_icon_btn(ui, p, Icon::Copy, None, "复制凭证 JSON", !busy).clicked() {
                    interacted = true;
                    copy_oidc_json(acc);
                }

                let ref_resp = compact_icon_btn(ui, p, Icon::Refresh, None, "刷新", !busy);
                if ref_resp.clicked() {
                    interacted = true;
                }
                egui::Popup::menu(&ref_resp)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        if ui.button("刷新密钥").clicked() {
                            self.actions.trigger_refresh_single(acc.id.clone(), BatchKind::Refresh);
                            ui.close();
                        }
                        if ui.button("刷新用量与积分").clicked() {
                            self.actions.trigger_refresh_single(acc.id.clone(), BatchKind::Check);
                            ui.close();
                        }
                    });

                let login_tint = if in_use { Some(p.success) } else { None };
                let login_resp = compact_icon_btn(
                    ui,
                    p,
                    Icon::Login,
                    login_tint,
                    "登录 / 退出登录",
                    !busy,
                );
                if login_resp.clicked() {
                    interacted = true;
                }
                egui::Popup::menu(&login_resp)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        if acc.is_active {
                            if ui.button(RichText::new("退出 Kiro IDE").color(p.danger)).clicked() {
                                self.actions.confirm_action = Some(ConfirmAction::LogoutIde);
                                ui.close();
                            }
                        } else if ui.button("登录 Kiro IDE").clicked() {
                            self.actions.trigger_switch_ide(acc);
                            ui.close();
                        }

                        if acc.is_active_cli == Some(true) {
                            if ui.button(RichText::new("退出 Kiro CLI（含 KiroCrew）").color(p.danger)).clicked() {
                                self.actions.confirm_action = Some(ConfirmAction::LogoutCli);
                                ui.close();
                            }
                        } else if ui.button("登录 Kiro CLI（含 KiroCrew）").clicked() {
                            self.actions.trigger_cli_or_all_with_check(acc, KiroToolsMode::Cli);
                            ui.close();
                        }

                        if !in_use && ui.button("全部登录").clicked() {
                            self.actions.trigger_cli_or_all_with_check(acc, KiroToolsMode::All);
                            ui.close();
                        }
                    });
            });
        });

        interacted
    }

    fn render_add_card(
        &self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        list_mode: bool,
        min_h: f32,
    ) {
        let p = shared.palette;
        let add_id = ui.make_persistent_id("acc_add_card");
        let hovered = ui.ctx().read_response(add_id).is_some_and(|r| r.hovered());
        let border_col = if hovered { p.primary } else { p.border_control };
        let shadow = if hovered && !list_mode {
            hover_shadow(p)
        } else {
            Shadow::NONE
        };

        let frame_resp = Frame::new()
            .fill(p.bg_card)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(14))
            .shadow(shadow)
            .inner_margin(Margin::same(if list_mode { 10 } else { 20 }))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if !list_mode && min_h > 40.0 {
                    ui.set_min_height((min_h - 40.0).max(80.0));
                }
                if list_mode {
                    ui.horizontal(|ui| {
                        ui.add_space((ui.available_width() * 0.5 - 80.0).max(0.0));
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        paint_icon(ui.painter(), ir, Icon::Plus, p.primary);
                        ui.label(strong("添加账号", 13.5).color(p.text_primary));
                        ui.label(RichText::new("在线登录或粘贴凭证").size(12.0).color(p.text_muted));
                    });
                } else {
                    let vpad = if min_h > 100.0 {
                        ((min_h - 40.0 - 66.0) * 0.5).max(16.0)
                    } else {
                        42.0
                    };
                    ui.vertical_centered(|ui| {
                        ui.add_space(vpad);
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                        paint_icon(ui.painter(), ir, Icon::Plus, p.primary);
                        ui.add_space(6.0);
                        ui.label(strong("添加账号", 15.0).color(p.text_primary));
                        ui.label(RichText::new("在线登录或粘贴凭证").size(12.0).color(p.text_muted));
                    });
                }
            });

        let rect = frame_resp.response.rect;
        let r_inner = rect.shrink(0.5);
        let stroke = Stroke::new(1.0, border_col);
        for seg in [
            [r_inner.left_top(), r_inner.right_top()],
            [r_inner.right_top(), r_inner.right_bottom()],
            [r_inner.right_bottom(), r_inner.left_bottom()],
            [r_inner.left_bottom(), r_inner.left_top()],
        ] {
            ui.painter().add(egui::Shape::dashed_line(&seg, stroke, 5.0, 4.0));
        }

        let resp = ui.interact(rect, add_id, Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() {
            shared.push(UiAction::OpenAccountModal(AccountModalRequest::Add));
        }
    }

    fn handle_selection_click(
        &mut self,
        id: &str,
        checked: bool,
        shift_held: bool,
        visible_ids: &[String],
    ) {
        if shift_held {
            if let Some(anchor) = &self.selection_anchor {
                if let (Some(a_idx), Some(b_idx)) = (
                    visible_ids.iter().position(|x| x == anchor),
                    visible_ids.iter().position(|x| x == id),
                ) {
                    let (start, end) = if a_idx <= b_idx { (a_idx, b_idx) } else { (b_idx, a_idx) };
                    for item in &visible_ids[start..=end] {
                        if checked {
                            self.selected_ids.insert(item.clone());
                        } else {
                            self.selected_ids.remove(item);
                        }
                    }
                    self.selection_anchor = Some(id.to_string());
                    return;
                }
            }
        }
        if checked {
            self.selected_ids.insert(id.to_string());
        } else {
            self.selected_ids.remove(id);
        }
        self.selection_anchor = Some(id.to_string());
    }
}

fn display_name_for_card(acc: &Account, settings: &AppSettings) -> String {
    if privacy_enabled_for(settings, "nickname") {
        return mask_nickname(&acc.email);
    }
    acc.nickname
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            acc.email
                .split('@')
                .next()
                .unwrap_or(&acc.email)
                .to_string()
        })
}

#[allow(clippy::too_many_arguments)]
fn render_card_tag_row(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    shared: &mut UiShared<'_>,
    acc: &Account,
    sub_text: &str,
    idp_text: &str,
    groups: &[AccountGroup],
    settings: &AppSettings,
) -> bool {
    let mut interacted = false;
    let hide_group = privacy_enabled_for(settings, "group");
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
        let sub_resp = soft_tag(
            ui,
            p,
            sub_text,
            sub_tag_color(&acc.subscription.sub_type),
            Some(Icon::Info),
            true,
        )
        .on_hover_text("管理订阅状态");
        if sub_resp.clicked() {
            shared.push(UiAction::OpenAccountModal(AccountModalRequest::Subscription(
                acc.id.clone(),
            )));
            interacted = true;
        }

        let _ = soft_tag(ui, p, idp_text, idp_tag_color(&acc.idp), None, false);

        for gid in group_ids_of_account(acc) {
            if let Some(g) = groups.iter().find(|g| g.id == gid) {
                let g_name = if hide_group { "***" } else { g.name.as_str() };
                let resp = soft_tag(ui, p, g_name, TagColor::Purple, None, false);
                if !hide_group {
                    let _ = resp.on_hover_text(format!("分组：{}", g.name));
                }
            }
        }
    });
    interacted
}

#[allow(clippy::too_many_arguments)]
fn render_card_usage_block(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    shared: &mut UiShared<'_>,
    acc: &Account,
    raw_pct: f64,
    pct_text: &str,
    u_col: Color32,
    updated_at: &str,
    precision: bool,
    mode: &str,
) -> bool {
    let usage_id = ui.make_persistent_id(("card_usage", &acc.id));
    let hovered = ui.ctx().read_response(usage_id).is_some_and(|r| r.hovered());
    let bg = if hovered { p.bg_code } else { p.bg_block };
    let updated_tip = format!(
        "点击查看积分变化 · 更新于 {}",
        format_full_datetime(acc.last_checked_at)
    );

    let frame = Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(
            11,
            if mode == "list" {
                7
            } else if mode == "compact" {
                8
            } else {
                9
            },
        ))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().interact_size.y = 16.0;
            ui.spacing_mut().item_spacing.y = if mode == "card" { 5.0 } else { 5.0 };
            let pair = format_credits_pair(
                Some(acc.usage.current),
                Some(acc.usage.limit),
                precision,
                false,
            );
            let ratio_0_1 = (raw_pct / 100.0).clamp(0.0, 1.0);
            if mode == "card" {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new("使用量").size(12.0).color(p.text_muted));
                    ui.label(RichText::new(updated_at).size(11.0).color(p.text_muted));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ant_percent_text(ui, pct_text, 19.0, 12.0, u_col);
                    });
                });
                ant_segmented_bar(ui, p, ratio_0_1, 13.0, u_col);
                ui.horizontal(|ui| {
                    ui.label(strong(&pair, 12.5).color(p.text_primary));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let reset_d = format_date_str(acc.usage.next_reset_date.as_deref());
                        ui.label(
                            RichText::new(format!("{reset_d} 重置"))
                                .size(11.5)
                                .color(p.text_muted),
                        );
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(11.5), Sense::hover());
                        paint_icon(ui.painter(), ir, Icon::Calendar, p.text_muted);
                    });
                });
            } else {
                let pct_w = ui
                    .painter()
                    .layout_no_wrap(
                        format!("{pct_text}%"),
                        FontId::new(16.0, egui::FontFamily::Name("bold".into())),
                        u_col,
                    )
                    .size()
                    .x
                    + 4.0;
                let bar_w = (ui.available_width() - pct_w - 8.0).max(50.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.allocate_ui_with_layout(
                        Vec2::new(bar_w, 13.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.set_width(bar_w);
                            ant_segmented_bar(ui, p, ratio_0_1, 13.0, u_col);
                        },
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ant_percent_text(ui, pct_text, 16.0, 11.5, u_col);
                    });
                });
                ui.horizontal(|ui| {
                    ui.label(strong(&pair, 12.0).color(p.text_primary));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.label(RichText::new(updated_at).size(11.0).color(p.text_muted));
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(11.0), Sense::hover());
                        paint_icon(ui.painter(), ir, Icon::Clock, p.text_muted);
                    });
                });
            }
        });

    let resp = ui
        .interact(frame.response.rect, usage_id, Sense::click())
        .on_hover_text(updated_tip);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if resp.clicked() {
        shared.push(UiAction::OpenAccountModal(AccountModalRequest::UsageHistory(
            acc.id.clone(),
        )));
        return true;
    }
    false
}

fn render_card_quota_block(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    acc: &Account,
    precision: bool,
) {
    Frame::new()
        .fill(p.bg_block)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 3.0;

            if let (Some(bc), Some(bl)) = (acc.usage.base_current, acc.usage.base_limit) {
                let exp = acc
                    .usage
                    .next_reset_date
                    .as_deref()
                    .map(|s| format!("至 {}", format_date_str(Some(s))));
                quota_detail_row(
                    ui,
                    p,
                    Color32::from_rgb(0x16, 0x77, 0xff),
                    "基础",
                    &format_credits_pair(Some(bc), Some(bl), precision, false),
                    exp.as_deref(),
                );
            }
            if let (Some(fc), Some(fl)) = (acc.usage.free_trial_current, acc.usage.free_trial_limit)
            {
                let exp = acc
                    .usage
                    .free_trial_expiry
                    .as_deref()
                    .map(|s| format!("至 {}", format_date_str(Some(s))));
                quota_detail_row(
                    ui,
                    p,
                    Color32::from_rgb(0x72, 0x2e, 0xd1),
                    "试用",
                    &format_credits_pair(Some(fc), Some(fl), precision, false),
                    exp.as_deref(),
                );
            }
            if let Some(bonuses) = &acc.usage.bonuses {
                for b in bonuses {
                    let lbl = if b.name.is_empty() { "奖励" } else { &b.name };
                    let exp = b
                        .expires_at
                        .as_deref()
                        .map(|s| format!("至 {}", format_date_str(Some(s))));
                    quota_detail_row(
                        ui,
                        p,
                        Color32::from_rgb(0x13, 0xc2, 0xc2),
                        lbl,
                        &format_credits_pair(Some(b.current), Some(b.limit), precision, false),
                        exp.as_deref(),
                    );
                }
            }
            let sub_val = acc
                .subscription
                .days_remaining
                .map(|d| format!("剩 {d} 天"))
                .unwrap_or_else(|| "周期未知".to_string());
            let sub_exp = if acc.subscription.expires_at.is_some() {
                format!("到期 {}", format_date(acc.subscription.expires_at))
            } else {
                format!("到期 {}", format_date_str(acc.usage.next_reset_date.as_deref()))
            };
            quota_detail_row(
                ui,
                p,
                Color32::from_rgb(0xfa, 0x8c, 0x16),
                "订阅",
                &sub_val,
                Some(&sub_exp),
            );
        });
}

fn quota_detail_row(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    dot_col: Color32,
    label: &str,
    value: &str,
    expiry: Option<&str>,
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (dr, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
        ui.painter().circle_filled(dr.center(), 3.0, dot_col);
        ui.label(RichText::new(label).size(11.5).color(p.text_muted));
        ui.label(RichText::new(value).size(11.5).color(p.text_primary));
        if let Some(exp) = expiry {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(exp).size(11.5).color(p.text_muted));
            });
        }
    });
}

fn render_card_error_line(ui: &mut egui::Ui, p: &ThemePalette, err: &str) {
    let bg = Color32::from_rgba_unmultiplied(p.danger.r(), p.danger.g(), p.danger.b(), 20);
    Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                egui::Label::new(RichText::new(err).size(11.5).color(p.danger)).truncate(),
            )
            .on_hover_text(err);
        });
}

fn trigger_batch_refresh(ids: Vec<String>, kind: BatchKind, is_full_or_list: bool) {
    if ids.is_empty() {
        return;
    }
    if is_full_or_list {
        mark_manual_full_refresh(kind);
    }
    let store = get_account_data();
    let final_ids = if matches!(kind, BatchKind::Check | BatchKind::Both) {
        let candidates: Vec<Account> = store
            .accounts
            .into_iter()
            .filter(|a| ids.contains(&a.id) && !should_skip_usage_refresh(a))
            .collect();
        oldest_checked_first(&candidates)
    } else {
        ids
    };
    if final_ids.is_empty() {
        toast("info", "没有可刷新的账号");
        return;
    }
    spawn(async move {
        let res = run_batch_operation(final_ids, kind, "manual").await;
        emit(AppEvent::SchedulerTick);
        toast(
            if res.failed > 0 { "warning" } else { "success" },
            format!(
                "批处理完成：成功 {}，失败 {}，跳过 {}",
                res.success, res.failed, res.skipped
            ),
        );
        crate::events::repaint();
    });
}

fn range_inputs(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    label: &str,
    min: &mut String,
    max: &mut String,
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{label}:")).small().color(p.text_muted));
        ui.add(egui::TextEdit::singleline(min).desired_width(55.0).hint_text("最小"));
        ui.label("-");
        ui.add(egui::TextEdit::singleline(max).desired_width(55.0).hint_text("最大"));
    });
}

fn cmp_opt_f64(a: Option<f64>, b: Option<f64>, dir: SortDir) -> std::cmp::Ordering {
    match (a, b) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(x), Some(y)) => {
            let ord = x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal);
            if dir == SortDir::Desc { ord.reverse() } else { ord }
        }
    }
}

fn cmp_opt_i64(a: Option<i64>, b: Option<i64>, dir: SortDir) -> std::cmp::Ordering {
    match (a, b) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(x), Some(y)) => {
            let ord = x.cmp(&y);
            if dir == SortDir::Desc { ord.reverse() } else { ord }
        }
    }
}
