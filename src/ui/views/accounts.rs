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
    copy_to_clipboard, display_email, display_note, format_checked_at, format_countdown,
    format_credits, format_credits_pair, format_full_datetime, idp_badge, mask_nickname,
    status_badge, subscription_badge, token_life_label, usage_color,
};
use crate::ui::theme::ThemePalette;
use crate::ui::transfer::{build_export_content, default_export_fields, ExportFormat};
use crate::ui::views::context::{AccountModalRequest, UiAction, UiShared};
use crate::ui::widgets::{
    badge_pill, card_shadow, chip_toggle, modal_window, section_card, side_drawer, status_dot_pill,
};
use crate::utils::now_ms;
use chrono::{Local, NaiveDate, TimeZone};
use egui::{Align, Color32, CornerRadius, Frame, Id, Layout, Margin, RichText, Stroke, Vec2};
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
    fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Email => "邮箱",
            Self::Nickname => "昵称",
            Self::Note => "备注",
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
            Self::Email => "邮箱",
            Self::Usage => "使用率",
            Self::UsedCredits => "已用额度",
            Self::RemainingCredits => "剩余额度",
            Self::Recent30 => "近 30 分钟消耗",
            Self::Recent60 => "近 60 分钟消耗",
            Self::Reset => "额度重置",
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

    fn arrow(self) -> &'static str {
        match self {
            Self::Asc => "↑",
            Self::Desc => "↓",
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

pub(crate) fn render_segmented_bar(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    percent_0_to_100: f64,
    segments: usize,
    height: f32,
    fill_color: Color32,
) {
    let w = ui.available_width().max(80.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, height), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let count = segments.max(4);
    let gap = 2.0;
    let seg_w = ((rect.width() - gap * (count as f32 - 1.0)) / count as f32).max(2.0);
    let ratio = (percent_0_to_100 / 100.0).clamp(0.0, 1.0);
    let filled = (ratio * count as f64).round() as usize;

    for i in 0..count {
        let x = rect.left() + i as f32 * (seg_w + gap);
        let seg_rect = egui::Rect::from_min_size(egui::pos2(x, rect.top()), Vec2::new(seg_w, height));
        let col = if i < filled {
            fill_color
        } else {
            palette.bar_off
        };
        painter.rect_filled(seg_rect, CornerRadius::same(2), col);
    }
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
            } else {
                "Kiro IDE 切号结果"
            };
            modal_window(ctx, "switch_result_modal", title, 520.0, &mut open, |ui| {
                self.render_switch_modal(ui, shared.palette, &mut modal);
            });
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
                ui.label(RichText::new(&body).color(shared.palette.text_primary));
                ui.add_space(14.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let btn = if danger {
                        egui::Button::new(RichText::new(confirm_label).color(Color32::WHITE))
                            .fill(shared.palette.danger)
                    } else {
                        egui::Button::new(confirm_label)
                    };
                    if ui.add(btn).clicked() {
                        accepted = true;
                    }
                    if ui.button("取消").clicked() {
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
        let (st_text, st_col) = status_badge(&acc.status);
        let (sub_text, sub_col) = subscription_badge(&acc.subscription.sub_type, acc.subscription.title.as_deref());
        let (idp_text, idp_col) = idp_badge(&acc.idp);
        let (tok_text, tok_col) = token_life_label(acc.credentials.expires_at);

        // Header badges + actions
        ui.horizontal_wrapped(|ui| {
            badge_pill(ui, st_text, st_col);
            badge_pill(ui, &sub_text, sub_col);
            badge_pill(ui, idp_text, idp_col);
            if acc.is_active {
                badge_pill(ui, "IDE 已登录", p.success);
            }
            if acc.is_active_cli == Some(true) {
                badge_pill(ui, "CLI 已登录", p.info);
            }
            if is_expiring_sub(acc) {
                if let Some(days) = acc.subscription.days_remaining {
                    badge_pill(ui, &format!("订阅剩余 {days} 天"), p.warning);
                }
            }
        });
        ui.add_space(6.0);

        // Quick action toolbar
        ui.horizontal_wrapped(|ui| {
            if !trashed {
                ui.menu_button("登录 / 退出 ▾", |ui| {
                    if ui.add_enabled(!busy, egui::Button::new("登录 Kiro IDE")).clicked() {
                        self.trigger_switch_ide(acc);
                        ui.close();
                    }
                    if ui.add_enabled(!busy, egui::Button::new("登录 Kiro CLI")).clicked() {
                        self.trigger_cli_or_all_with_check(acc, KiroToolsMode::Cli);
                        ui.close();
                    }
                    if ui.add_enabled(!busy, egui::Button::new("同时登录 IDE & CLI")).clicked() {
                        self.trigger_cli_or_all_with_check(acc, KiroToolsMode::All);
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("退出 IDE 登录").clicked() {
                        self.confirm_action = Some(ConfirmAction::LogoutIde);
                        ui.close();
                    }
                    if ui.button("退出 CLI 登录").clicked() {
                        self.confirm_action = Some(ConfirmAction::LogoutCli);
                        ui.close();
                    }
                });
                ui.menu_button("刷新 ▾", |ui| {
                    if ui.add_enabled(!busy, egui::Button::new("刷新用量")).clicked() {
                        self.trigger_refresh_single(acc.id.clone(), BatchKind::Check);
                        ui.close();
                    }
                    if ui.add_enabled(!busy, egui::Button::new("刷新 Token")).clicked() {
                        self.trigger_refresh_single(acc.id.clone(), BatchKind::Refresh);
                        ui.close();
                    }
                    if ui.add_enabled(!busy, egui::Button::new("全部刷新")).clicked() {
                        self.trigger_refresh_single(acc.id.clone(), BatchKind::Both);
                        ui.close();
                    }
                });
                if ui.button("复制 OIDC").clicked() {
                    copy_oidc_json(acc);
                }
                if ui.button("对话测活").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Test(acc.id.clone())));
                }
                if ui.button("API Key").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::CreateApiKey(acc.id.clone())));
                }
                if ui.button("订阅").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Subscription(acc.id.clone())));
                }
                if ui.button("趋势").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::UsageHistory(acc.id.clone())));
                }
                if ui.button("模型").clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::ModelList(acc.id.clone())));
                }
                if ui.button("官网").clicked() {
                    self.trigger_portal(acc.clone());
                }
            }
            if ui.button("编辑").clicked() {
                shared.push(UiAction::OpenAccountModal(AccountModalRequest::Edit(acc.id.clone())));
            }
            if ui.button("导出").clicked() {
                shared.push(UiAction::OpenAccountModal(AccountModalRequest::Export(vec![acc.id.clone()])));
            }
            if trashed {
                if ui.button("还原").clicked() {
                    restore_accounts(&[acc.id.clone()]);
                }
            }
            if ui
                .button(RichText::new(if trashed { "彻底删除" } else { "移入回收站" }).color(p.danger))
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

        ui.add_space(10.0);

        if let Some(err) = acc.last_error.as_deref().filter(|s| !s.trim().is_empty()) {
            section_card(ui, p, |ui| {
                ui.label(RichText::new("最近错误").strong().color(p.danger));
                ui.label(RichText::new(err).color(p.danger).small());
            });
            ui.add_space(8.0);
        }

        // 基本信息
        section_card(ui, p, |ui| {
            ui.label(RichText::new("基本信息").strong().color(p.text_primary));
            ui.add_space(4.0);
            kv_row_copy(ui, p, "邮箱", &account_display_email(acc, settings), Some(&acc.email));
            if let Some(nick) = acc.nickname.as_deref().filter(|s| !s.is_empty()) {
                let shown = if privacy_enabled_for(settings, "nickname") {
                    mask_nickname(nick)
                } else {
                    nick.to_string()
                };
                kv_row_copy(ui, p, "昵称", &shown, Some(nick));
            }
            if let Some(uid) = acc.user_id.as_deref().filter(|s| !s.is_empty()) {
                kv_row_copy(ui, p, "User ID", uid, Some(uid));
            }
            let region = acc.credentials.region.as_deref().unwrap_or("us-east-1");
            kv_row(ui, p, "区域", region);
            if !acc.note.as_deref().unwrap_or("").is_empty() {
                kv_row(ui, p, "备注", &account_display_note(acc, settings));
            }
            let gids = group_ids_of_account(acc);
            if !gids.is_empty() {
                let groups = store.groups.as_deref().unwrap_or(&[]);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("分组:").small().color(p.text_muted));
                    for gid in gids {
                        let name = groups
                            .iter()
                            .find(|g| g.id == gid)
                            .map(|g| g.name.as_str())
                            .unwrap_or(&gid);
                        badge_pill(ui, name, p.primary);
                    }
                });
            }
            kv_row(ui, p, "Token 寿命", &tok_text);
            ui.horizontal(|ui| {
                ui.label(RichText::new("状态:").small().color(p.text_muted));
                badge_pill(ui, &tok_text, tok_col);
            });
            kv_row(ui, p, "最近检查", &format_checked_at(acc.last_checked_at));
            kv_row(ui, p, "创建时间", &format_full_datetime(Some(acc.created_at)));
            kv_row(
                ui,
                p,
                "最近使用",
                &format_full_datetime((acc.last_used_at > 0).then_some(acc.last_used_at)),
            );
        });

        ui.add_space(8.0);

        // 额度与订阅明细
        section_card(ui, p, |ui| {
            let prec = settings.usage_precision;
            ui.horizontal(|ui| {
                ui.label(RichText::new("额度与订阅").strong().color(p.text_primary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{:.1}%", acc.usage.percent_used * 100.0))
                            .strong()
                            .color(usage_color(acc.usage.percent_used)),
                    );
                });
            });
            ui.add_space(4.0);
            render_segmented_bar(
                ui,
                p,
                acc.usage.percent_used * 100.0,
                40,
                10.0,
                usage_color(acc.usage.percent_used),
            );
            ui.add_space(6.0);
            kv_row(
                ui,
                p,
                "总用量",
                &format_credits_pair(Some(acc.usage.current), Some(acc.usage.limit), prec, false),
            );
            if let (Some(bc), Some(bl)) = (acc.usage.base_current, acc.usage.base_limit) {
                kv_row(
                    ui,
                    p,
                    "基础额度",
                    &format_credits_pair(Some(bc), Some(bl), prec, false),
                );
            }
            if let (Some(fc), Some(fl)) = (acc.usage.free_trial_current, acc.usage.free_trial_limit)
            {
                let exp = acc.usage.free_trial_expiry.as_deref().unwrap_or("");
                let val = if exp.is_empty() {
                    format_credits_pair(Some(fc), Some(fl), prec, false)
                } else {
                    format!("{} (到期 {exp})", format_credits_pair(Some(fc), Some(fl), prec, false))
                };
                kv_row(ui, p, "免费试用", &val);
            }
            if let Some(bonuses) = &acc.usage.bonuses {
                for b in bonuses {
                    let label = if b.name.is_empty() { &b.code } else { &b.name };
                    let pair = format_credits_pair(Some(b.current), Some(b.limit), prec, false);
                    let val = match &b.expires_at {
                        Some(exp) if !exp.is_empty() => format!("{pair} · 到期 {exp}"),
                        _ => pair,
                    };
                    kv_row(ui, p, &format!("赠送: {label}"), &val);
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
                    kv_row(
                        ui,
                        p,
                        "超额计费",
                        &format!("{} {} {}", if enabled { "已开启" } else { "未开启" }, rate, cap),
                    );
                }
            }
            if let Some(reset) = &acc.usage.next_reset_date {
                let cd = next_reset_ms(acc)
                    .map(|ms| format!(" ({})", format_countdown(Some(ms))))
                    .unwrap_or_default();
                kv_row(ui, p, "下次重置", &format!("{reset}{cd}"));
            }
            if let Some(days) = acc.subscription.days_remaining {
                kv_row(ui, p, "订阅剩余", &format!("{days} 天"));
            }
        });

        ui.add_space(8.0);

        // 凭据（可切换显示）
        section_card(ui, p, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("认证凭据").strong().color(p.text_primary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if self.reveal_secrets { "隐藏明文" } else { "显示明文" };
                    if ui.small_button(label).clicked() {
                        self.reveal_secrets = !self.reveal_secrets;
                    }
                });
            });
            ui.add_space(4.0);
            let show = self.reveal_secrets;
            secret_row(ui, p, "RefreshToken", &acc.credentials.refresh_token, show);
            secret_row(ui, p, "AccessToken", &acc.credentials.access_token, show);
            if let Some(cid) = acc.credentials.client_id.as_deref().filter(|s| !s.is_empty()) {
                secret_row(ui, p, "ClientId", cid, show);
            }
            if let Some(cs) = acc.credentials.client_secret.as_deref().filter(|s| !s.is_empty()) {
                secret_row(ui, p, "ClientSecret", cs, show);
            }
            if let Some(arn) = acc.profile_arn.as_deref().filter(|s| !s.is_empty()) {
                kv_row_copy(ui, p, "Profile ARN", arn, Some(arn));
            }
            if let Some(url) = acc.credentials.start_url.as_deref().filter(|s| !s.is_empty()) {
                kv_row_copy(ui, p, "Start URL", url, Some(url));
            }
            if let Some(pw) = acc.password.as_deref().filter(|s| !s.is_empty()) {
                secret_row(ui, p, "密码", pw, show);
            }
        });
    }

    fn render_switch_modal(
        &mut self,
        ui: &mut egui::Ui,
        p: &ThemePalette,
        modal: &mut SwitchModalState,
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(&modal.email).strong().color(p.text_primary));
            badge_pill(ui, &modal.provider, p.primary);
        });
        ui.add_space(8.0);

        if let Some(res) = &modal.ide_result {
            section_card(ui, p, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Kiro IDE 写入成功").strong().color(p.success));
                    if res.verified {
                        badge_pill(ui, "实网验证通过", p.success);
                    } else {
                        badge_pill(ui, "未验证 / 警告", p.warning);
                    }
                });
                if let Some(err) = &res.verify_error {
                    ui.label(RichText::new(err).small().color(p.warning));
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Token 路径:").small().color(p.text_muted));
                    ui.label(RichText::new(&res.token_path).small().monospace());
                    if ui.small_button("定位").clicked() {
                        reveal_exported(Path::new(&res.token_path));
                    }
                });
                if let Some(reg) = &res.client_reg_path {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("ClientReg:").small().color(p.text_muted));
                        ui.label(RichText::new(reg).small().monospace());
                        if ui.small_button("定位").clicked() {
                            reveal_exported(Path::new(reg));
                        }
                    });
                }
                if let Some(notes) = &res.notes {
                    for n in notes {
                        ui.label(RichText::new(format!("• {n}")).small().color(p.text_muted));
                    }
                }
            });
            ui.add_space(6.0);
        } else if let Some(err) = &modal.ide_error {
            section_card(ui, p, |ui| {
                ui.label(RichText::new("Kiro IDE 登录失败").strong().color(p.danger));
                ui.label(RichText::new(err).small().color(p.danger));
            });
            ui.add_space(6.0);
        }

        if let Some(cli) = &modal.cli_result {
            section_card(ui, p, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Kiro CLI 写入成功").strong().color(p.info));
                    if cli.verified {
                        badge_pill(ui, "已验证", p.success);
                    } else {
                        badge_pill(ui, "待验证", p.warning);
                    }
                    if cli.keychain_written {
                        badge_pill(ui, "已写入 Keychain", p.info);
                    }
                });
                if let Some(err) = &cli.verify_error {
                    ui.label(RichText::new(err).small().color(p.warning));
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new("CLI DB:").small().color(p.text_muted));
                    ui.label(RichText::new(&cli.db_path).small().monospace());
                    if ui.small_button("定位").clicked() {
                        reveal_exported(Path::new(&cli.db_path));
                    }
                });
                if let Some(bk) = &cli.backup_path {
                    ui.label(RichText::new(format!("备份路径: {bk}")).small().color(p.text_muted));
                }
                for n in &cli.notes {
                    ui.label(RichText::new(format!("• {n}")).small().color(p.text_muted));
                }
            });
            ui.add_space(6.0);
        } else if let Some(err) = &modal.cli_error {
            section_card(ui, p, |ui| {
                ui.label(RichText::new("Kiro CLI 登录失败").strong().color(p.danger));
                ui.label(RichText::new(err).small().color(p.danger));
            });
            ui.add_space(6.0);
        }

        if let Some((ok, msg)) = &modal.restart_msg {
            let col = if *ok { p.success } else { p.warning };
            ui.label(RichText::new(msg).small().color(col));
            ui.add_space(4.0);
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if modal.ide_result.is_some() {
                let lbl = if modal.restarting_ide {
                    "正在重启 Kiro IDE…"
                } else {
                    "重启 Kiro IDE"
                };
                if ui
                    .add_enabled(!modal.restarting_ide, egui::Button::new(lbl).fill(p.primary))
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
            }
        });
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
                ui.label(RichText::new("Kiro CLI 状态").strong());
                if info.kiro_cli.installed {
                    badge_pill(ui, "已安装", p.success);
                } else {
                    badge_pill(ui, "未安装", p.danger);
                }
                if info.kiro_cli.db_exists {
                    badge_pill(ui, "DB 已初始化", p.success);
                } else {
                    badge_pill(ui, "DB 未初始化", p.warning);
                }
            });
            if let Some(path) = &info.kiro_cli.path {
                ui.label(RichText::new(format!("路径: {path}")).small().monospace().color(p.text_muted));
            }
            if !info.kiro_cli.installed || !info.kiro_cli.db_exists {
                ui.add_space(4.0);
                ui.label(RichText::new("安装 / 初始化命令：").small().color(p.text_muted));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(os_cmd).small().monospace());
                    if ui.small_button("复制").clicked() {
                        let _ = copy_to_clipboard(os_cmd);
                        toast("success", "已复制安装命令");
                    }
                    if ui.small_button("下载页").clicked() {
                        spawn(async {
                            let _ = open_url("https://kiro.dev/docs/cli/installation/", None).await;
                        });
                    }
                });
                if !info.kiro_cli.db_exists && info.kiro_cli.installed {
                    ui.label(
                        RichText::new("请至少运行一次 `kiro-cli --version` 或 `kiro-cli login` 以生成本地 auth DB。")
                            .small()
                            .color(p.warning),
                    );
                }
            }
        });

        ui.add_space(6.0);

        section_card(ui, p, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Crew 状态").strong());
                if info.crew.installed {
                    badge_pill(ui, "已安装", p.success);
                } else {
                    badge_pill(ui, "未检测到", p.warning);
                }
            });
            if let Some(path) = &info.crew.path {
                ui.label(RichText::new(format!("路径: {path}")).small().monospace().color(p.text_muted));
            }
            if !info.crew.installed {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(crew_cmd).small().monospace());
                    if ui.small_button("复制").clicked() {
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
                    .add_enabled(
                        can_proceed,
                        egui::Button::new(RichText::new(lbl).color(Color32::WHITE)).fill(p.primary),
                    )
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
            if ui.button("重新检测").clicked() {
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

fn kv_row(ui: &mut egui::Ui, p: &ThemePalette, label: &str, val: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!("{label}:")).small().color(p.text_muted));
        ui.label(RichText::new(val).small().color(p.text_primary));
    });
}

fn kv_row_copy(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    label: &str,
    shown: &str,
    raw: Option<&str>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!("{label}:")).small().color(p.text_muted));
        ui.label(RichText::new(shown).small().color(p.text_primary));
        if let Some(r) = raw.filter(|s| !s.is_empty()) {
            if ui.small_button("复制").clicked() {
                let _ = copy_to_clipboard(r);
                toast("success", format!("已复制{label}"));
            }
        }
    });
}

fn secret_row(ui: &mut egui::Ui, p: &ThemePalette, label: &str, raw: &str, reveal: bool) {
    if raw.is_empty() {
        return;
    }
    let shown = if reveal {
        raw.to_string()
    } else if raw.len() > 14 {
        format!("{}••••••••{}", &raw[..6], &raw[raw.len() - 4..])
    } else {
        "••••••••".to_string()
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!("{label}:")).small().color(p.text_muted));
        ui.label(RichText::new(shown).small().monospace().color(p.text_primary));
        if ui.small_button("复制").clicked() {
            let _ = copy_to_clipboard(raw);
            toast("success", format!("已复制 {label}"));
        }
    });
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
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(if self.filter.queries.is_empty() {
                    "批量查询"
                } else {
                    "批量查询 ●"
                })
                .on_hover_text("批量输入多条邮箱/昵称/备注进行筛选")
                .clicked()
            {
                shared.push(UiAction::OpenAccountModal(AccountModalRequest::BatchQuery(
                    self.filter.queries.clone(),
                )));
            }

            egui::ComboBox::from_id_salt(Id::NULL.with("acc_search_scope"))
                .selected_text(self.filter.search_scope.label())
                .width(70.0)
                .show_ui(ui, |ui| {
                    for scope in [
                        SearchScope::All,
                        SearchScope::Email,
                        SearchScope::Nickname,
                        SearchScope::Note,
                    ] {
                        ui.selectable_value(&mut self.filter.search_scope, scope, scope.label());
                    }
                });

            ui.add(
                egui::TextEdit::singleline(&mut self.filter.search)
                    .desired_width(220.0)
                    .hint_text("搜索邮箱 / 昵称 / 备注…"),
            );

            if !self.filter.search.is_empty() && ui.small_button("✕").clicked() {
                self.filter.search.clear();
            }

            if !self.filter.queries.is_empty() {
                let total_q = self.filter.queries.len();
                badge_pill(ui, &format!("批量命中 {query_hits}/{total_q}"), p.info);
                if ui.small_button("清除批量").clicked() {
                    self.filter.queries.clear();
                }
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("+ 添加账号").color(Color32::WHITE))
                            .fill(p.primary),
                    )
                    .on_hover_text("在线登录、OIDC 凭据或本机导入")
                    .clicked()
                {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Add));
                }

                ui.menu_button("导入 ▾", |ui| {
                    if ui.button("从文件导入 (JSON / TXT / CSV)").clicked() {
                        shared.push(UiAction::OpenAccountModal(AccountModalRequest::ImportFile));
                        ui.close();
                    }
                    if ui.button("从文本导入 (粘贴凭据)").clicked() {
                        shared.push(UiAction::OpenAccountModal(AccountModalRequest::ImportText));
                        ui.close();
                    }
                });

                let export_ids = if !self.selected_ids.is_empty() {
                    self.selected_ids.iter().cloned().collect()
                } else {
                    visible_ids.to_vec()
                };
                let export_lbl = if self.selected_ids.is_empty() {
                    "导出".to_string()
                } else {
                    format!("导出 ({})", self.selected_ids.len())
                };
                if ui.button(export_lbl).clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Export(export_ids)));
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

        ui.horizontal_wrapped(|ui| {
            let count_text = if self.filter.trash_view {
                format!("回收站 {} 个", filtered.len())
            } else if filtered.len() != normal_accounts.len() {
                format!("显示 {} / {} 个账号", filtered.len(), normal_accounts.len())
            } else {
                format!("共 {} 个账号", normal_accounts.len())
            };
            ui.label(RichText::new(count_text).small().color(p.text_muted));

            if !self.filter.trash_view {
                badge_pill(ui, &format!("正常 {active_count}"), p.success);
                if error_count > 0 {
                    badge_pill(ui, &format!("异常 {error_count}"), p.danger);
                }
                if expiring_count > 0 {
                    let is_exp_filter = self.filter.statuses.iter().any(|s| s == "expiring");
                    if chip_toggle(ui, p, &format!("即将过期 {expiring_count}"), is_exp_filter)
                        .clicked()
                    {
                        toggle_vec_item(&mut self.filter.statuses, "expiring");
                    }
                }
            }

            if self.filter.has_any_criteria() && ui.small_button("重置筛选").clicked() {
                let trash = self.filter.trash_view;
                self.filter = AccountFilter {
                    trash_view: trash,
                    ..Default::default()
                };
            }

            ui.separator();

            // Filter, Group, Sort, Refresh, Privacy, DisplayMode, Trash
            let fc = self.filter.active_filter_count();
            let filter_lbl = if fc > 0 {
                format!("筛选 ({fc})")
            } else {
                "筛选".to_string()
            };
            if chip_toggle(ui, p, &filter_lbl, self.filter_panel_open || fc > 0).clicked() {
                self.filter_panel_open = !self.filter_panel_open;
                if self.filter_panel_open {
                    self.group_panel_open = false;
                    self.privacy_panel_open = false;
                }
            }

            let gc = self.filter.group_ids.len();
            let group_lbl = if gc > 0 {
                format!("分组 ({gc})")
            } else {
                "分组".to_string()
            };
            if chip_toggle(ui, p, &group_lbl, self.group_panel_open || gc > 0).clicked() {
                self.group_panel_open = !self.group_panel_open;
                if self.group_panel_open {
                    self.filter_panel_open = false;
                    self.privacy_panel_open = false;
                }
            }

            ui.menu_button(format!("排序: {} {}", self.sort_key.label(), self.sort_dir.arrow()), |ui| {
                for &k in AccountSortKey::ALL {
                    let selected = self.sort_key == k;
                    let text = if selected {
                        format!("{} {}", k.label(), self.sort_dir.arrow())
                    } else {
                        k.label().to_string()
                    };
                    if ui.selectable_label(selected, text).clicked() {
                        if selected {
                            self.sort_dir.toggle();
                        } else {
                            self.sort_key = k;
                        }
                        ui.close();
                    }
                }
            });

            if !self.filter.trash_view {
                ui.menu_button("刷新 ▾", |ui| {
                    let target_ids: Vec<String> = if !self.selected_ids.is_empty() {
                        self.selected_ids.iter().cloned().collect()
                    } else {
                        visible_ids.to_vec()
                    };
                    let scope = if self.selected_ids.is_empty() { "当前列表" } else { "已选" };
                    if ui.button(format!("刷新{scope}用量")).clicked() {
                        trigger_batch_refresh(target_ids.clone(), BatchKind::Check, self.selected_ids.is_empty());
                        ui.close();
                    }
                    if ui.button(format!("刷新{scope} Token")).clicked() {
                        trigger_batch_refresh(target_ids.clone(), BatchKind::Refresh, self.selected_ids.is_empty());
                        ui.close();
                    }
                    if ui.button(format!("全部刷新 ({scope})")).clicked() {
                        trigger_batch_refresh(target_ids, BatchKind::Both, self.selected_ids.is_empty());
                        ui.close();
                    }
                });
            }

            let priv_lbl = if settings.privacy_mode { "隐私: 开" } else { "隐私: 关" };
            if chip_toggle(ui, p, priv_lbl, self.privacy_panel_open || settings.privacy_mode)
                .clicked()
            {
                self.privacy_panel_open = !self.privacy_panel_open;
                if self.privacy_panel_open {
                    self.filter_panel_open = false;
                    self.group_panel_open = false;
                }
            }

            let cur_mode = settings.account_display_mode.as_str();
            ui.menu_button(
                match cur_mode {
                    "compact" => "视图: 紧凑 ▾",
                    "list" => "视图: 列表 ▾",
                    _ => "视图: 卡片 ▾",
                },
                |ui| {
                    for (val, label) in [("card", "卡片视图"), ("compact", "紧凑视图"), ("list", "列表视图")] {
                        if ui.selectable_label(cur_mode == val, label).clicked() {
                            set_settings(json!({ "accountDisplayMode": val }));
                            ui.close();
                        }
                    }
                },
            );

            let trash_lbl = if trashed_count > 0 {
                format!("回收站 ({trashed_count})")
            } else {
                "回收站".to_string()
            };
            if chip_toggle(ui, p, &trash_lbl, self.filter.trash_view).clicked() {
                self.filter.trash_view = !self.filter.trash_view;
                self.selected_ids.clear();
                self.selection_anchor = None;
            }
        });

        // Selection batch toolbar
        if !self.selected_ids.is_empty() || !visible_ids.is_empty() {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let sel_count = self.selected_ids.len();
                let all_selected = !visible_ids.is_empty()
                    && visible_ids.iter().all(|id| self.selected_ids.contains(id));
                if ui
                    .small_button(if all_selected { "取消全选" } else { "全选当前" })
                    .clicked()
                {
                    if all_selected {
                        for id in visible_ids {
                            self.selected_ids.remove(id);
                        }
                    } else {
                        for id in visible_ids {
                            self.selected_ids.insert(id.clone());
                        }
                    }
                }
                if sel_count > 0 {
                    ui.label(RichText::new(format!("已选 {sel_count} 项")).small().strong().color(p.primary));
                    if ui.small_button("清空选择").clicked() {
                        self.selected_ids.clear();
                        self.selection_anchor = None;
                    }
                    let sel_vec: Vec<String> = self.selected_ids.iter().cloned().collect();
                    if self.filter.trash_view {
                        if ui.small_button("移出回收站").clicked() {
                            restore_accounts(&sel_vec);
                            self.selected_ids.clear();
                        }
                        if ui
                            .small_button(RichText::new("彻底删除").color(p.danger))
                            .clicked()
                        {
                            if settings.confirm_before_delete {
                                self.actions.confirm_action = Some(ConfirmAction::DeleteBatch {
                                    ids: sel_vec,
                                    permanent: true,
                                });
                            } else {
                                delete_or_trash_accounts(&sel_vec, true);
                                self.selected_ids.clear();
                            }
                        }
                    } else {
                        ui.menu_button("批量操作 ▾", |ui| {
                            if ui.button("批量修改备注").clicked() {
                                shared.push(UiAction::OpenAccountModal(AccountModalRequest::BatchNote(sel_vec.clone())));
                                ui.close();
                            }
                            if ui.button("设置分组").clicked() {
                                shared.push(UiAction::OpenAccountModal(AccountModalRequest::GroupPicker(sel_vec.clone())));
                                ui.close();
                            }
                            if ui.button("批量生成 API Key").clicked() {
                                shared.push(UiAction::OpenAccountModal(AccountModalRequest::BatchCreateApiKey(sel_vec.clone())));
                                ui.close();
                            }
                            if ui.button("批量生成订阅链接").clicked() {
                                shared.push(UiAction::OpenAccountModal(AccountModalRequest::BatchSubscription(sel_vec.clone())));
                                ui.close();
                            }
                            if ui.button("批量获取模型").clicked() {
                                shared.push(UiAction::OpenAccountModal(AccountModalRequest::BatchModels(sel_vec.clone())));
                                ui.close();
                            }
                            ui.separator();
                            if ui.button("导出所选").clicked() {
                                shared.push(UiAction::OpenAccountModal(AccountModalRequest::Export(sel_vec.clone())));
                                ui.close();
                            }
                        });
                        if ui
                            .small_button(RichText::new("移入回收站").color(p.danger))
                            .clicked()
                        {
                            if settings.confirm_before_delete {
                                self.actions.confirm_action = Some(ConfirmAction::DeleteBatch {
                                    ids: sel_vec,
                                    permanent: false,
                                });
                            } else {
                                delete_or_trash_accounts(&sel_vec, false);
                                self.selected_ids.clear();
                            }
                        }
                    }
                }
            });
        }
    }

    fn render_filter_panel(&mut self, ui: &mut egui::Ui, p: &ThemePalette) {
        section_card(ui, p, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("高级筛选").strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("关闭").clicked() {
                        self.filter_panel_open = false;
                    }
                    if ui.small_button("清空高级筛选").clicked() {
                        self.filter.clear_advanced();
                    }
                });
            });
            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("状态:").small().color(p.text_muted));
                for (val, lbl) in [
                    ("active", "正常"),
                    ("expiring", "即将过期"),
                    ("error", "异常"),
                    ("banned", "封禁"),
                    ("expired", "过期"),
                    ("unknown", "未知"),
                ] {
                    let on = self.filter.statuses.iter().any(|s| s == val);
                    if chip_toggle(ui, p, lbl, on).clicked() {
                        toggle_vec_item(&mut self.filter.statuses, val);
                    }
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("订阅:").small().color(p.text_muted));
                for s in ["Free", "Pro", "Pro+", "Power", "Enterprise"] {
                    let on = self.filter.subscriptions.iter().any(|x| x == s);
                    if chip_toggle(ui, p, s, on).clicked() {
                        toggle_vec_item(&mut self.filter.subscriptions, s);
                    }
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("登录方式:").small().color(p.text_muted));
                for idp in ["BuilderId", "Google", "Github", "Enterprise"] {
                    let on = self.filter.idps.iter().any(|x| x == idp);
                    if chip_toggle(ui, p, idp, on).clicked() {
                        toggle_vec_item(&mut self.filter.idps, idp);
                    }
                }
                ui.separator();
                ui.label(RichText::new("Token:").small().color(p.text_muted));
                for (val, lbl) in [("valid", "有效"), ("expiring", "临期"), ("expired", "过期")] {
                    let on = self.filter.token_states.iter().any(|x| x == val);
                    if chip_toggle(ui, p, lbl, on).clicked() {
                        toggle_vec_item(&mut self.filter.token_states, val);
                    }
                }
            });

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                range_inputs(ui, p, "使用率 (%)", &mut self.filter.usage_min, &mut self.filter.usage_max);
                range_inputs(ui, p, "已用积分", &mut self.filter.credit_min, &mut self.filter.credit_max);
                range_inputs(ui, p, "剩余积分", &mut self.filter.remaining_min, &mut self.filter.remaining_max);
                range_inputs(ui, p, "订阅剩余天数", &mut self.filter.days_remaining_min, &mut self.filter.days_remaining_max);
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("添加日期 (YYYY-MM-DD):").small().color(p.text_muted));
                ui.add(egui::TextEdit::singleline(&mut self.filter.created_from).desired_width(95.0).hint_text("起始"));
                ui.label("~");
                ui.add(egui::TextEdit::singleline(&mut self.filter.created_to).desired_width(95.0).hint_text("结束"));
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
                ui.label(RichText::new("按分组筛选").strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("关闭").clicked() {
                        self.group_panel_open = false;
                    }
                    if ui.small_button("管理分组").clicked() {
                        shared.push(UiAction::OpenAccountModal(AccountModalRequest::GroupManage));
                    }
                    if !self.filter.group_ids.is_empty() && ui.small_button("全部").clicked() {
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
                if ui.checkbox(&mut priv_on, "开启隐私遮罩模式").changed() {
                    set_settings(json!({ "privacyMode": priv_on }));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("关闭").clicked() {
                        self.privacy_panel_open = false;
                    }
                });
            });
            let mut fields = if settings.account_privacy_fields.is_empty() {
                vec!["email".into(), "nickname".into(), "note".into()]
            } else {
                settings.account_privacy_fields.clone()
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("遮罩字段:").small().color(p.text_muted));
                let mut changed = false;
                for (key, lbl) in [("email", "邮箱"), ("nickname", "昵称"), ("note", "备注")] {
                    let mut on = fields.iter().any(|f| f == key);
                    if ui.checkbox(&mut on, lbl).changed() {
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
            ui.add_space(4.0);
            Frame::new()
                .fill(p.primary_soft)
                .stroke(Stroke::new(1.0, p.primary))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(format!("{} ({}/{})", task.label, task.done, task.total))
                                .small()
                                .color(p.text_primary),
                        );
                        if let Some(lid) = &task.log_id {
                            if ui.small_button("详情").clicked() {
                                shared.push(UiAction::OpenRefreshDetail { log_id: lid.clone() });
                            }
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button(if task.aborting { "正在停止…" } else { "停止" }).clicked() {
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
        if filtered.is_empty() && self.filter.trash_view {
            section_card(ui, p, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(24.0);
                    ui.label(RichText::new("回收站为空").size(15.0).color(p.text_muted));
                    ui.add_space(24.0);
                });
            });
            return;
        }

        let mode = settings.account_display_mode.as_str();
        let shift_held = ui.ctx().input(|i| i.modifiers.shift);
        let groups = store.groups.as_deref().unwrap_or(&[]);

        if mode == "list" {
            for acc in filtered {
                self.render_account_row_or_card(
                    ui,
                    shared,
                    settings,
                    groups,
                    acc,
                    visible_ids,
                    shift_held,
                    now,
                    "list",
                );
                ui.add_space(6.0);
            }
            if !self.filter.trash_view {
                self.render_add_card(ui, shared, true);
            }
            return;
        }

        let min_col_w = if mode == "compact" { 270.0 } else { 330.0 };
        let avail_w = ui.available_width().max(260.0);
        let cols = ((avail_w / min_col_w).floor() as usize).clamp(1, 3);
        let gap = 10.0;
        let col_w = ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).max(220.0);

        let total_items = filtered.len() + if self.filter.trash_view { 0 } else { 1 };
        let rows = total_items.div_ceil(cols);

        for r in 0..rows {
            ui.horizontal_top(|ui| {
                for c in 0..cols {
                    let idx = r * cols + c;
                    if idx < filtered.len() {
                        let acc = filtered[idx];
                        ui.allocate_ui_with_layout(
                            Vec2::new(col_w, 0.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_min_width(col_w);
                                self.render_account_row_or_card(
                                    ui,
                                    shared,
                                    settings,
                                    groups,
                                    acc,
                                    visible_ids,
                                    shift_held,
                                    now,
                                    mode,
                                );
                            },
                        );
                    } else if idx == filtered.len() && !self.filter.trash_view {
                        ui.allocate_ui_with_layout(
                            Vec2::new(col_w, 0.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_min_width(col_w);
                                self.render_add_card(ui, shared, false);
                            },
                        );
                    }
                }
            });
            ui.add_space(10.0);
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
        now: i64,
        mode: &str,
    ) {
        let p = shared.palette;
        let is_selected = self.selected_ids.contains(&acc.id);
        let busy = self.actions.busy_ids.contains(&acc.id);
        let trashed = is_account_trashed(acc);
        let border_col = if is_selected {
            p.primary
        } else if acc.is_active {
            p.success
        } else {
            p.border
        };
        let fill_col = if is_selected { p.primary_soft } else { p.bg_card };

        let card_resp = Frame::new()
            .fill(fill_col)
            .stroke(Stroke::new(if is_selected || acc.is_active { 1.4 } else { 1.0 }, border_col))
            .corner_radius(CornerRadius::same(12))
            .shadow(card_shadow(p))
            .inner_margin(Margin::same(if mode == "compact" { 12 } else { 14 }))
            .show(ui, |ui| {
                let (st_text, st_col) = status_badge(&acc.status);
                let (sub_text, sub_col) =
                    subscription_badge(&acc.subscription.sub_type, acc.subscription.title.as_deref());
                let (idp_text, idp_col) = idp_badge(&acc.idp);
                let (tok_text, tok_col) = token_life_label(acc.credentials.expires_at);
                let pct = (acc.usage.percent_used * 100.0).clamp(0.0, 100.0);
                let u_col = usage_color(acc.usage.percent_used);

                // Top header row
                ui.horizontal(|ui| {
                    let mut checked = is_selected;
                    if ui.checkbox(&mut checked, "").changed() {
                        self.handle_selection_click(&acc.id, checked, shift_held, visible_ids);
                    }
                    let title = account_display_title(acc, settings);
                    let title_resp = ui
                        .add(
                            egui::Label::new(
                                RichText::new(title)
                                    .size(14.0)
                                    .strong()
                                    .color(p.text_primary),
                            )
                            .sense(egui::Sense::click()),
                        )
                        .on_hover_text("点击查看账号详情");
                    if title_resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if title_resp.clicked() {
                        self.actions.open_detail(acc.id.clone());
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if busy {
                            ui.spinner();
                        }
                        if ui
                            .add(
                                egui::Button::new(RichText::new(&sub_text).small().color(sub_col))
                                    .frame(false),
                            )
                            .on_hover_text("查看订阅与升级")
                            .clicked()
                        {
                            shared.push(UiAction::OpenAccountModal(AccountModalRequest::Subscription(
                                acc.id.clone(),
                            )));
                        }
                        status_dot_pill(ui, st_text, st_col);
                        if acc.is_active_cli == Some(true) {
                            badge_pill(ui, "CLI", p.info);
                        }
                        if acc.is_active {
                            badge_pill(ui, "IDE", p.success);
                        }
                    });
                });

                // Identity / Email / Note / Group badges
                let email_shown = account_display_email(acc, settings);
                let mut meta_parts = vec![email_shown];
                if let Some(days) = acc.subscription.days_remaining {
                    if days <= 7 {
                        meta_parts.push(format!("剩 {days} 天"));
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(meta_parts.join(" · ")).small().color(p.text_muted));
                    badge_pill(ui, idp_text, idp_col);
                    for gid in group_ids_of_account(acc) {
                        if let Some(g) = groups.iter().find(|g| g.id == gid) {
                            badge_pill(ui, &g.name, p.primary);
                        }
                    }
                });

                let note_shown = account_display_note(acc, settings);
                if !note_shown.is_empty() {
                    ui.label(RichText::new(format!("备注: {note_shown}")).small().color(p.text_muted));
                }

                ui.add_space(4.0);

                // Usage Bar & Credits (clickable -> UsageHistory)
                let seg_count = if mode == "list" { 28 } else { 40 };
                let usage_resp = ui
                    .vertical(|ui| {
                        render_segmented_bar(ui, p, pct, seg_count, 8.0, u_col);
                        ui.add_space(3.0);
                        ui.horizontal(|ui| {
                            let pair = format_credits_pair(
                                Some(acc.usage.current),
                                Some(acc.usage.limit),
                                settings.usage_precision,
                                mode != "card",
                            );
                            ui.label(RichText::new(pair).small().strong().color(p.text_primary));
                            ui.label(RichText::new(format!("({pct:.1}%)")).small().color(u_col));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(RichText::new(&tok_text).small().color(tok_col));
                                if let Some(reset_ms) = next_reset_ms(acc) {
                                    ui.label(
                                        RichText::new(format!("重置 {}", format_countdown(Some(reset_ms))))
                                            .small()
                                            .color(p.text_muted),
                                    );
                                }
                            });
                        });
                        if mode == "card" {
                            let mut sub_lines = Vec::new();
                            if let (Some(bc), Some(bl)) = (acc.usage.base_current, acc.usage.base_limit) {
                                sub_lines.push(format!(
                                    "基础 {}",
                                    format_credits_pair(Some(bc), Some(bl), settings.usage_precision, true)
                                ));
                            }
                            if let (Some(fc), Some(fl)) = (acc.usage.free_trial_current, acc.usage.free_trial_limit) {
                                sub_lines.push(format!(
                                    "试用 {}",
                                    format_credits_pair(Some(fc), Some(fl), settings.usage_precision, true)
                                ));
                            }
                            if let Some(bonuses) = &acc.usage.bonuses {
                                if !bonuses.is_empty() {
                                    let b_cur: f64 = bonuses.iter().map(|b| b.current).sum();
                                    let b_lim: f64 = bonuses.iter().map(|b| b.limit).sum();
                                    sub_lines.push(format!(
                                        "赠送 {}",
                                        format_credits_pair(Some(b_cur), Some(b_lim), settings.usage_precision, true)
                                    ));
                                }
                            }
                            if let Some(ru) = self.recent_usage.get(&acc.id) {
                                if ru.m30 > 0.0 || ru.m60 > 0.0 {
                                    sub_lines.push(format!(
                                        "近30m {} · 60m {}",
                                        format_credits(Some(ru.m30), settings.usage_precision),
                                        format_credits(Some(ru.m60), settings.usage_precision)
                                    ));
                                }
                            }
                            if !sub_lines.is_empty() {
                                ui.label(RichText::new(sub_lines.join(" · ")).small().color(p.text_muted));
                            }
                        }
                    })
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_text("点击查看用量历史趋势");
                if usage_resp.clicked() {
                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::UsageHistory(
                        acc.id.clone(),
                    )));
                }

                // Error line
                if let Some(err) = acc.last_error.as_deref().filter(|s| !s.trim().is_empty()) {
                    let short = if err.chars().count() > 54 {
                        let s: String = err.chars().take(54).collect();
                        format!("{s}…")
                    } else {
                        err.to_string()
                    };
                    ui.label(RichText::new(short).small().color(p.danger))
                        .on_hover_text(err);
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

                // Action buttons row
                ui.horizontal_wrapped(|ui| {
                    if trashed {
                        if ui.small_button("还原").clicked() {
                            restore_accounts(&[acc.id.clone()]);
                        }
                        if ui
                            .small_button(RichText::new("彻底删除").color(p.danger))
                            .clicked()
                        {
                            if settings.confirm_before_delete {
                                self.actions.confirm_action = Some(ConfirmAction::DeleteSingle {
                                    id: acc.id.clone(),
                                    permanent: true,
                                });
                            } else {
                                delete_or_trash_accounts(&[acc.id.clone()], true);
                            }
                        }
                    } else {
                        ui.menu_button("登录 ▾", |ui| {
                            if ui.add_enabled(!busy, egui::Button::new("登录 Kiro IDE")).clicked() {
                                self.actions.trigger_switch_ide(acc);
                                ui.close();
                            }
                            if ui.add_enabled(!busy, egui::Button::new("登录 Kiro CLI")).clicked() {
                                self.actions.trigger_cli_or_all_with_check(acc, KiroToolsMode::Cli);
                                ui.close();
                            }
                            if ui.add_enabled(!busy, egui::Button::new("同时登录 IDE & CLI")).clicked() {
                                self.actions.trigger_cli_or_all_with_check(acc, KiroToolsMode::All);
                                ui.close();
                            }
                            if acc.is_active || acc.is_active_cli == Some(true) {
                                ui.separator();
                            }
                            if acc.is_active && ui.button("退出 IDE 登录").clicked() {
                                self.actions.confirm_action = Some(ConfirmAction::LogoutIde);
                                ui.close();
                            }
                            if acc.is_active_cli == Some(true) && ui.button("退出 CLI 登录").clicked() {
                                self.actions.confirm_action = Some(ConfirmAction::LogoutCli);
                                ui.close();
                            }
                        });

                        ui.menu_button("刷新 ▾", |ui| {
                            if ui.add_enabled(!busy, egui::Button::new("刷新用量")).clicked() {
                                self.actions.trigger_refresh_single(acc.id.clone(), BatchKind::Check);
                                ui.close();
                            }
                            if ui.add_enabled(!busy, egui::Button::new("刷新 Token")).clicked() {
                                self.actions.trigger_refresh_single(acc.id.clone(), BatchKind::Refresh);
                                ui.close();
                            }
                            if ui.add_enabled(!busy, egui::Button::new("全部刷新")).clicked() {
                                self.actions.trigger_refresh_single(acc.id.clone(), BatchKind::Both);
                                ui.close();
                            }
                        });

                        if ui.small_button("测活").clicked() {
                            shared.push(UiAction::OpenAccountModal(AccountModalRequest::Test(acc.id.clone())));
                        }
                        if ui.small_button("Key").clicked() {
                            shared.push(UiAction::OpenAccountModal(AccountModalRequest::CreateApiKey(acc.id.clone())));
                        }
                        if ui.small_button("OIDC").on_hover_text("复制 OIDC JSON").clicked() {
                            copy_oidc_json(acc);
                        }
                        if mode == "card" {
                            if ui.small_button("模型").clicked() {
                                shared.push(UiAction::OpenAccountModal(AccountModalRequest::ModelList(acc.id.clone())));
                            }
                            if ui.small_button("官网").clicked() {
                                self.actions.trigger_portal(acc.clone());
                            }
                            if ui.small_button("编辑").clicked() {
                                shared.push(UiAction::OpenAccountModal(AccountModalRequest::Edit(acc.id.clone())));
                            }
                        } else {
                            ui.menu_button("更多 ▾", |ui| {
                                if ui.button("详情").clicked() {
                                    self.actions.open_detail(acc.id.clone());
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
                                if ui.button("用量历史").clicked() {
                                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::UsageHistory(acc.id.clone())));
                                    ui.close();
                                }
                                if ui.button("打开官网").clicked() {
                                    self.actions.trigger_portal(acc.clone());
                                    ui.close();
                                }
                                if ui.button("编辑").clicked() {
                                    shared.push(UiAction::OpenAccountModal(AccountModalRequest::Edit(acc.id.clone())));
                                    ui.close();
                                }
                                if ui.button("导出").clicked() {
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
                            });
                        }
                    }
                    let _ = now;
                });
            })
            .response;

        // Right-click context menu
        let menu_ids: Vec<String> = if is_selected && self.selected_ids.len() > 1 {
            self.selected_ids.iter().cloned().collect()
        } else {
            vec![acc.id.clone()]
        };
        card_resp.context_menu(|ui| {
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
    }

    fn render_add_card(&self, ui: &mut egui::Ui, shared: &mut UiShared<'_>, list_mode: bool) {
        let p = shared.palette;
        let resp = Frame::new()
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(if list_mode { 10 } else { 20 }))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    if !list_mode {
                        ui.add_space(18.0);
                    }
                    ui.label(RichText::new("+ 添加账号").size(15.0).color(p.primary));
                    ui.label(RichText::new("在线登录 / OIDC 凭据 / 本机同步").small().color(p.text_muted));
                    if !list_mode {
                        ui.add_space(18.0);
                    }
                });
            })
            .response
            .interact(egui::Sense::click());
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
