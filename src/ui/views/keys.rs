// API Key 管理与本地网关接管视图：100% 对齐 KeysView.vue / KeyCard.vue / ApiKeyFilterPanel.vue / ApiKeyDetailDrawer.vue
use crate::accounts::usage_history::{get_recent_usage, RecentUsage};
use crate::events::{repaint, toast, AppEvent};
use crate::export::export_to_file;
use crate::gateway::scheduler::{
    cancel_sync, mark_manual_full_sync, scheduler_snapshot, sync_keys_batch, KeyBatchResult,
};
use crate::gateway::{
    configure_gateway, delete_key, detect_kiro_capability, disable_gateway, enable_gateway,
    get_gateway_stats, get_gateway_status, inspect_gateway_conflict, list_key_model_details,
    load_keys, select_key, set_keys_trashed, sync_key, update_key, update_key_region,
    KeyDataStatusResult,
};
use crate::kiro::process::restart_kiro_ide;
use crate::runtime::spawn;
use crate::store::aux::{read_aux_field, set_aux_field};
use crate::store::{get_key_data_arc, get_settings, set_settings};
use crate::types::{
    group_ids_of_key, is_credential_rejected, is_key_trashed, AccountGroup, AppSettings,
    GatewayPorts, KeyEntry, KeyGatewayConflict, KeyGatewayData, KeyGatewayStatus,
    KeyGatewayUsageStats, KiroCapability, KiroModelInfo, RestartIdeResult, DEFAULT_REGION,
};
use crate::ui::helpers::{
    copy_to_clipboard, display_email, display_key, display_note, display_user_id,
    format_credits_pair, format_date, format_full_datetime, format_rate, key_status_badge,
    subscription_badge, usage_color,
};
use crate::ui::modals::key_modals::{
    alert_box, count_keys_by_group, primary_button, region_label, region_selector_ui,
    sorted_key_groups, GatewayHistoryMetric, GatewayHistoryModalState, KiroCliConnectModalState,
    UNGROUPED_ID,
};
use crate::ui::theme::ThemePalette;
use crate::ui::views::context::{KeyModalRequest, UiAction, UiShared};
use crate::ui::widgets::{badge_pill, modal_window, section_card, side_drawer};
use crate::utils::now_ms;
use chrono::{Duration as ChronoDuration, Local, NaiveDate, TimeZone};
use egui::{Color32, CornerRadius, Frame, Margin, RichText, Stroke, Vec2};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SORT_PREF_STORE: &str = "kiro-ui-prefs";
const SORT_PREF_FIELD: &str = "keysSort";
const BATCH_QUERY_LIMIT: usize = 1000;
const KIRO_DOWNLOAD_URL: &str = "https://kiro.dev/downloads/";

const SUBSCRIPTION_TIERS: &[(&str, &str)] = &[
    ("Free", "Free"),
    ("Pro", "Pro"),
    ("Pro_Plus", "Pro+"),
    ("Pro_Max", "Pro Max"),
    ("Power", "Power"),
    ("Teams", "Teams"),
    ("Student", "Student"),
];

const KEY_STATUS_OPTIONS: &[(&str, &str)] = &[
    ("normal", "正常"),
    ("error", "异常"),
    ("unchecked", "未检查"),
];

// ============ 搜索 / 排序 / 筛选状态 ============

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SearchScope {
    #[default]
    All,
    Key,
    Email,
    Note,
}

impl SearchScope {
    fn label(self) -> &'static str {
        match self {
            Self::All => "智能搜索",
            Self::Key => "API Key",
            Self::Email => "邮箱",
            Self::Note => "备注",
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            Self::All => "搜索 API Key / 邮箱 / 备注",
            Self::Key => "只搜 API Key",
            Self::Email => "只搜邮箱",
            Self::Note => "只搜备注",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum KeySortField {
    #[default]
    CreatedAt,
    Email,
    Usage,
    UsedCredits,
    RemainingCredits,
    Recent30,
    Recent60,
    Reset,
}

impl KeySortField {
    const ALL: &'static [KeySortField] = &[
        Self::CreatedAt,
        Self::Email,
        Self::Usage,
        Self::UsedCredits,
        Self::RemainingCredits,
        Self::Recent30,
        Self::Recent60,
        Self::Reset,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::CreatedAt => "createdAt",
            Self::Email => "email",
            Self::Usage => "usage",
            Self::UsedCredits => "usedCredits",
            Self::RemainingCredits => "remainingCredits",
            Self::Recent30 => "recent30",
            Self::Recent60 => "recent60",
            Self::Reset => "reset",
        }
    }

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
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|f| f.as_str() == s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SortDir {
    #[default]
    Desc,
    Asc,
}

impl SortDir {
    fn as_str(self) -> &'static str {
        match self {
            Self::Desc => "desc",
            Self::Asc => "asc",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Desc => "降序",
            Self::Asc => "升序",
        }
    }
}

#[derive(Default)]
struct KeyFilterState {
    subscriptions: HashSet<String>,
    statuses: HashSet<String>,
    group_ids: HashSet<String>,
    usage_min: String,
    usage_max: String,
    credit_min: String,
    credit_max: String,
    remaining_min: String,
    remaining_max: String,
    days_min: String,
    days_max: String,
    created_from: Option<i64>,
    created_to: Option<i64>,
    created_from_text: String,
    created_to_text: String,
}

impl KeyFilterState {
    fn reset_panel(&mut self) {
        self.subscriptions.clear();
        self.statuses.clear();
        self.usage_min.clear();
        self.usage_max.clear();
        self.credit_min.clear();
        self.credit_max.clear();
        self.remaining_min.clear();
        self.remaining_max.clear();
        self.days_min.clear();
        self.days_max.clear();
        self.created_from = None;
        self.created_to = None;
        self.created_from_text.clear();
        self.created_to_text.clear();
    }

    fn active_panel_count(&self) -> usize {
        self.subscriptions.len()
            + self.statuses.len()
            + usize::from(parse_opt_f64(&self.usage_min).is_some())
            + usize::from(parse_opt_f64(&self.usage_max).is_some())
            + usize::from(parse_opt_f64(&self.credit_min).is_some())
            + usize::from(parse_opt_f64(&self.credit_max).is_some())
            + usize::from(parse_opt_f64(&self.remaining_min).is_some())
            + usize::from(parse_opt_f64(&self.remaining_max).is_some())
            + usize::from(parse_opt_i64(&self.days_min).is_some())
            + usize::from(parse_opt_i64(&self.days_max).is_some())
            + usize::from(self.created_from.is_some() || self.created_to.is_some())
    }
}

fn parse_opt_f64(raw: &str) -> Option<f64> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

fn parse_opt_i64(raw: &str) -> Option<i64> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    t.parse::<i64>().ok().filter(|&v| v >= 0)
}

fn parse_date_ms(raw: &str, end_of_day: bool) -> Option<i64> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let date = NaiveDate::parse_from_str(t, "%Y-%m-%d").ok()?;
    let naive = if end_of_day {
        date.and_hms_milli_opt(23, 59, 59, 999)?
    } else {
        date.and_hms_milli_opt(0, 0, 0, 0)?
    };
    Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| Local.from_local_datetime(&naive).latest())
        .map(|dt| dt.timestamp_millis())
}

// ============ 弹窗与交互子状态 ============

#[derive(Debug, Clone)]
enum ConflictOrigin {
    Toggle,
    Select(String),
}

#[derive(Debug, Clone)]
enum GatewayConfirm {
    Select(KeyEntry),
    Toggle { enabling: bool, entry: Option<KeyEntry> },
    SwitchKey(KeyEntry),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestartPromptReason {
    GatewayEnabled,
    GatewayDisabled,
    KeySelected,
}

#[derive(Debug, Clone)]
struct RestartPrompt {
    reason: RestartPromptReason,
    key_id: Option<String>,
    need_restart: bool,
}

#[derive(Debug, Clone)]
struct DeleteConfirm {
    ids: Vec<String>,
    title: String,
    content: String,
    in_trash: bool,
}

// ============ 业务派生计算（与 shared/refreshPolicy.ts / keyEntry.ts 一致） ============

fn key_issue_of(entry: &KeyEntry) -> Option<&str> {
    entry
        .last_error
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| entry.last_chat_error.as_deref().filter(|s| !s.is_empty()))
}

fn key_status_key(entry: &KeyEntry) -> &'static str {
    if key_issue_of(entry).is_some() {
        "error"
    } else if entry.last_checked_at.is_some() {
        "normal"
    } else {
        "unchecked"
    }
}

fn key_tier(entry: &KeyEntry) -> String {
    crate::types::normalize_subscription_type(entry.subscription.as_deref().unwrap_or(""))
}

fn key_usage_ratio(entry: &KeyEntry) -> f64 {
    match (entry.used_credits, entry.total_credits) {
        (Some(used), Some(total)) if total.is_finite() && total > 0.0 => {
            (used / total).clamp(0.0, 1.0)
        }
        _ => 0.0,
    }
}

fn key_days_remaining(entry: &KeyEntry) -> Option<i64> {
    let at = entry.next_reset_at?;
    let days = ((at - now_ms()) as f64 / 86_400_000.0).ceil() as i64;
    Some(days.max(0))
}

fn is_permanent_failure(message: &str) -> bool {
    let m = message.to_lowercase();
    if m.is_empty() {
        return false;
    }
    if m.contains("429") || m.contains("too many requests") {
        return false;
    }
    if m.contains("timeout") || m.contains("fetch failed") {
        return false;
    }
    // 检查 \b5\d\d\b
    for tok in m.split(|c: char| !c.is_ascii_alphanumeric()) {
        if tok.len() == 3 && tok.starts_with('5') && tok.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
    }
    if is_credential_rejected(&m) {
        return true;
    }
    if m.contains("accountsuspended") || m.contains("suspended") || m.contains("banned") {
        return true;
    }
    m.contains("403") || m.contains("forbidden")
}

fn should_skip_key_refresh(entry: &KeyEntry) -> bool {
    key_issue_of(entry).is_some_and(is_permanent_failure)
}

fn compact_number(n: f64) -> String {
    if n == 0.0 {
        return "0".to_string();
    }
    if n < 1000.0 {
        return format!("{:.0}", n);
    }
    if n < 1_000_000.0 {
        if n < 10_000.0 {
            format!("{:.1}k", n / 1000.0)
        } else {
            format!("{:.0}k", n / 1000.0)
        }
    } else {
        format!("{:.1}M", n / 1_000_000.0)
    }
}

fn key_confirm_label(entry: &KeyEntry, mask_key: bool, mask_note: bool) -> String {
    let k = display_key(&entry.key, mask_key);
    let n = display_note(entry.note.as_deref(), mask_note);
    if n.is_empty() {
        k
    } else {
        format!("{n}（{k}）")
    }
}

fn draw_segmented_bar(ui: &mut egui::Ui, palette: &ThemePalette, ratio: f64, height: f32) {
    const BAR_COUNT: usize = 40;
    let avail_w = ui.available_width().max(80.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, height), egui::Sense::hover());
    let painter = ui.painter();
    let gap = if rect.width() < 140.0 { 1.0 } else { 2.0 };
    let seg_w = ((rect.width() - gap * (BAR_COUNT as f32 - 1.0)) / BAR_COUNT as f32).max(1.2);
    let filled = (ratio.clamp(0.0, 1.0) * BAR_COUNT as f64).round() as usize;
    let fill_col = usage_color(ratio);
    for i in 0..BAR_COUNT {
        let x0 = rect.min.x + (i as f32) * (seg_w + gap);
        let seg = egui::Rect::from_min_size(egui::pos2(x0, rect.min.y), Vec2::new(seg_w, height));
        let col = if i < filled { fill_col } else { palette.bar_off };
        painter.rect_filled(seg, CornerRadius::same(2), col);
    }
}

fn parse_batch_query_lines(text: &str) -> (Vec<String>, usize) {
    let mut seen = HashSet::new();
    let mut all = Vec::new();
    for raw in text.lines() {
        let v = raw.trim().to_lowercase();
        if !v.is_empty() && seen.insert(v.clone()) {
            all.push(v);
        }
    }
    let overflow = all.len().saturating_sub(BATCH_QUERY_LIMIT);
    all.truncate(BATCH_QUERY_LIMIT);
    (all, overflow)
}

fn query_text_of(entry: &KeyEntry, scope: SearchScope) -> String {
    match scope {
        SearchScope::All => format!(
            "{} {} {}",
            entry.key,
            entry.email.as_deref().unwrap_or(""),
            entry.note.as_deref().unwrap_or("")
        )
        .to_lowercase(),
        SearchScope::Key => entry.key.to_lowercase(),
        SearchScope::Email => entry.email.as_deref().unwrap_or("").to_lowercase(),
        SearchScope::Note => entry.note.as_deref().unwrap_or("").to_lowercase(),
    }
}

// ============ 主视图状态 KeysViewState ============

#[derive(Default)]
pub struct KeysViewState {
    initialized: bool,
    data_arc: Option<Arc<KeyGatewayData>>,
    data: KeyGatewayData,
    status: Option<KeyGatewayStatus>,
    capability: Option<KiroCapability>,
    stats: HashMap<String, KeyGatewayUsageStats>,
    last_stats_poll: Option<Instant>,
    recent_usage: HashMap<String, RecentUsage>,
    last_recent_fetch: Option<Instant>,

    // 搜索、筛选、分组、排序、回收站、多选
    search: String,
    search_scope: SearchScope,
    batch_query: Vec<String>,
    batch_query_open: bool,
    batch_query_text: String,
    filter_open: bool,
    filter: KeyFilterState,
    group_open: bool,
    sort_field: KeySortField,
    sort_dir: SortDir,
    trash_view: bool,
    selected_ids: Vec<String>,
    last_clicked_id: Option<String>,

    // 视图内抽屉与弹窗
    detail_key_id: Option<String>,
    detail_show_secret: bool,
    edit_note_id: Option<String>,
    edit_note_text: String,
    region_target_id: Option<String>,
    region_input: String,
    models_target_id: Option<String>,
    models_loading: bool,
    models_error: String,
    models_list: Vec<KiroModelInfo>,
    delete_confirm: Option<DeleteConfirm>,
    config_open: bool,
    config_krs: u16,
    config_cps: u16,
    gateway_confirm: Option<GatewayConfirm>,
    conflict_prompt: Option<(KeyGatewayConflict, Option<String>)>,
    restart_prompt: Option<RestartPrompt>,
    unsupported_modal_open: bool,

    // 复用 key_modals 里的网关历史与 Kiro CLI 弹窗
    gateway_history: GatewayHistoryModalState,
    kiro_cli: KiroCliConnectModalState,

    // 异步状态标志与结果通道
    busy_select: HashSet<String>,
    busy_sync: HashSet<String>,
    toggling_gateway: bool,
    inspecting_conflict: bool,
    forcing_takeover: bool,
    restarting_ide: bool,
    saving_config: bool,
    saving_region: bool,
    syncing_all: bool,

    cap_rx: Arc<Mutex<Option<KiroCapability>>>,
    status_rx: Arc<Mutex<Option<KeyGatewayStatus>>>,
    toggle_rx: Arc<Mutex<Option<(bool, Option<String>, bool, Result<KeyGatewayStatus, String>)>>>,
    conflict_rx: Arc<Mutex<Option<(ConflictOrigin, Option<String>, Option<KeyGatewayConflict>)>>>,
    select_rx: Arc<Mutex<Option<(String, Result<KeyDataStatusResult, String>)>>>,
    sync_rx: Arc<Mutex<Option<(String, Result<KeyGatewayData, String>)>>>,
    sync_all_rx: Arc<Mutex<Option<(bool, usize, KeyBatchResult)>>>,
    config_rx: Arc<Mutex<Option<Result<KeyDataStatusResult, String>>>>,
    region_rx: Arc<Mutex<Option<(String, Result<KeyDataStatusResult, String>)>>>,
    restart_rx: Arc<Mutex<Option<RestartIdeResult>>>,
    models_rx: Arc<Mutex<Option<(String, Result<Vec<KiroModelInfo>, String>)>>>,
    export_single_rx: Arc<Mutex<Option<Result<bool, String>>>>,
}

impl KeysViewState {
    fn ensure_init(&mut self) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        self.data = load_keys();
        self.data_arc = Some(get_key_data_arc());
        self.stats = get_gateway_stats();
        self.last_stats_poll = Some(Instant::now());

        if let Some(saved_sort) = read_aux_field::<String>(SORT_PREF_STORE, SORT_PREF_FIELD) {
            if let Some((f, d)) = saved_sort.split_once(':') {
                if let Some(field) = KeySortField::from_str(f) {
                    self.sort_field = field;
                    self.sort_dir = if d == "asc" {
                        SortDir::Asc
                    } else {
                        SortDir::Desc
                    };
                }
            }
        }

        let cap_out = self.cap_rx.clone();
        spawn(async move {
            let cap = detect_kiro_capability(false).await;
            *cap_out.lock().unwrap() = Some(cap);
            repaint();
        });

        let st_out = self.status_rx.clone();
        spawn(async move {
            let st = get_gateway_status(None, false).await;
            *st_out.lock().unwrap() = Some(st);
            repaint();
        });
    }

    fn save_sort_pref(&self) {
        let val = format!("{}:{}", self.sort_field.as_str(), self.sort_dir.as_str());
        set_aux_field(SORT_PREF_STORE, SORT_PREF_FIELD, &val);
    }

    fn sync_store_snapshot(&mut self) {
        let latest_arc = get_key_data_arc();
        let changed = self
            .data_arc
            .as_ref()
            .is_none_or(|cur| !Arc::ptr_eq(cur, &latest_arc));
        if changed {
            self.data = (*latest_arc).clone();
            self.data_arc = Some(latest_arc);
            self.prune_ui_for_existing_keys();
            if matches!(
                self.sort_field,
                KeySortField::Recent30 | KeySortField::Recent60
            ) {
                self.refresh_recent_usage();
            }
        }
    }

    fn refresh_recent_usage(&mut self) {
        let ids: Vec<String> = self
            .data
            .keys
            .iter()
            .filter(|k| is_key_trashed(k) == self.trash_view)
            .map(|k| format!("key:{}", k.id))
            .collect();
        self.recent_usage = get_recent_usage(&ids, None);
        self.last_recent_fetch = Some(Instant::now());
    }

    fn prune_ui_for_existing_keys(&mut self) {
        let alive: HashSet<&str> = self.data.keys.iter().map(|k| k.id.as_str()).collect();
        self.selected_ids.retain(|id| alive.contains(id.as_str()));
        if self
            .detail_key_id
            .as_deref()
            .is_some_and(|id| !alive.contains(id))
        {
            self.detail_key_id = None;
        }
        if self
            .edit_note_id
            .as_deref()
            .is_some_and(|id| !alive.contains(id))
        {
            self.edit_note_id = None;
        }
        if self
            .region_target_id
            .as_deref()
            .is_some_and(|id| !alive.contains(id))
        {
            self.region_target_id = None;
        }
        if self
            .models_target_id
            .as_deref()
            .is_some_and(|id| !alive.contains(id))
        {
            self.models_target_id = None;
        }
        if let Some(ref mut rp) = self.restart_prompt {
            if rp.key_id.as_deref().is_some_and(|id| !alive.contains(id)) {
                self.restart_prompt = None;
            }
        }
        if let Some((_, Some(ref kid))) = self.conflict_prompt {
            if !alive.contains(kid.as_str()) {
                self.conflict_prompt = None;
            }
        }
    }

    fn clear_deleted_key_ui(&mut self, deleted_ids: &[String]) {
        let del: HashSet<&str> = deleted_ids.iter().map(String::as_str).collect();
        self.selected_ids.retain(|id| !del.contains(id.as_str()));
        if self
            .detail_key_id
            .as_deref()
            .is_some_and(|id| del.contains(id))
        {
            self.detail_key_id = None;
        }
        if self
            .edit_note_id
            .as_deref()
            .is_some_and(|id| del.contains(id))
        {
            self.edit_note_id = None;
        }
        if self
            .region_target_id
            .as_deref()
            .is_some_and(|id| del.contains(id))
        {
            self.region_target_id = None;
        }
        if self
            .models_target_id
            .as_deref()
            .is_some_and(|id| del.contains(id))
        {
            self.models_target_id = None;
        }
        if self
            .restart_prompt
            .as_ref()
            .and_then(|r| r.key_id.as_deref())
            .is_some_and(|id| del.contains(id))
        {
            self.restart_prompt = None;
        }
        if self
            .conflict_prompt
            .as_ref()
            .and_then(|(_, kid)| kid.as_deref())
            .is_some_and(|id| del.contains(id))
        {
            self.conflict_prompt = None;
        }
    }

    pub fn on_event(&mut self, event: &AppEvent) {
        match event {
            AppEvent::KeyGatewayChanged(st) => {
                self.status = Some(st.clone());
                self.data = load_keys();
                self.data_arc = Some(get_key_data_arc());
                self.stats = get_gateway_stats();
            }
            AppEvent::SchedulerTick | AppEvent::RefreshLogUpdated(_) => {
                self.data = load_keys();
                self.data_arc = Some(get_key_data_arc());
                if matches!(
                    self.sort_field,
                    KeySortField::Recent30 | KeySortField::Recent60
                ) {
                    self.refresh_recent_usage();
                }
            }
            _ => {}
        }
    }

    fn poll_async(&mut self, ctx: &egui::Context) {
        if let Some(cap) = self.cap_rx.lock().unwrap().take() {
            self.capability = Some(cap);
        }
        if let Some(st) = self.status_rx.lock().unwrap().take() {
            self.status = Some(st);
        }
        let toggle_msg = self.toggle_rx.lock().unwrap().take();
        if let Some((enabling, key_id, force, res)) = toggle_msg {
            self.toggling_gateway = false;
            self.forcing_takeover = false;
            if let Some(ref kid) = key_id {
                self.busy_select.remove(kid);
            }
            match res {
                Ok(st) => {
                    let need_restart = st.need_restart;
                    self.status = Some(st);
                    self.data = load_keys();
                    self.data_arc = Some(get_key_data_arc());
                    if force {
                        self.conflict_prompt = None;
                        toast("success", "已强制接管 Kiro IDE 的 AI 请求端点");
                    }
                    self.gateway_confirm = None;
                    self.restart_prompt = Some(RestartPrompt {
                        reason: if enabling {
                            RestartPromptReason::GatewayEnabled
                        } else {
                            RestartPromptReason::GatewayDisabled
                        },
                        key_id: if enabling {
                            key_id.or_else(|| self.data.active_key_id.clone())
                        } else {
                            None
                        },
                        need_restart,
                    });
                }
                Err(err) => {
                    if force {
                        toast("error", format!("强制接管失败：{err}"));
                    } else if enabling && err.contains("本地网关") {
                        self.start_conflict_inspect(ConflictOrigin::Toggle, key_id);
                    } else {
                        toast(
                            "error",
                            if enabling {
                                format!("开启网关失败：{err}")
                            } else {
                                err
                            },
                        );
                    }
                }
            }
        }
        if let Some((origin, key_id, conflict_opt)) = self.conflict_rx.lock().unwrap().take() {
            self.inspecting_conflict = false;
            if let Some(conflict) = conflict_opt {
                self.conflict_prompt = Some((conflict, key_id));
            } else {
                match origin {
                    ConflictOrigin::Toggle => {
                        let first = key_id
                            .and_then(|id| self.data.keys.iter().find(|k| k.id == id).cloned())
                            .or_else(|| self.data.keys.first().cloned());
                        if let Some(entry) = first {
                            self.gateway_confirm = Some(GatewayConfirm::Toggle {
                                enabling: true,
                                entry: Some(entry),
                            });
                        } else {
                            toast("warn", "请先添加 API Key");
                        }
                    }
                    ConflictOrigin::Select(kid) => {
                        if let Some(entry) = self.data.keys.iter().find(|k| k.id == kid).cloned() {
                            self.gateway_confirm = Some(GatewayConfirm::Select(entry));
                        }
                    }
                }
            }
        }
        if let Some((kid, res)) = self.select_rx.lock().unwrap().take() {
            self.busy_select.remove(&kid);
            match res {
                Ok(out) => {
                    self.data = out.data;
                    self.data_arc = Some(get_key_data_arc());
                    self.status = Some(out.status);
                    self.gateway_confirm = None;
                    self.restart_prompt = Some(RestartPrompt {
                        reason: RestartPromptReason::KeySelected,
                        key_id: Some(kid),
                        need_restart: false,
                    });
                }
                Err(e) => toast("error", e),
            }
        }
        if let Some((kid, res)) = self.sync_rx.lock().unwrap().take() {
            self.busy_sync.remove(&kid);
            match res {
                Ok(data) => {
                    self.data = data;
                    self.data_arc = Some(get_key_data_arc());
                    toast("success", "订阅与额度已同步");
                }
                Err(e) => {
                    self.data = load_keys();
                    self.data_arc = Some(get_key_data_arc());
                    toast("error", e);
                }
            }
        }
        if let Some((is_full, skipped, res)) = self.sync_all_rx.lock().unwrap().take() {
            self.syncing_all = false;
            self.data = load_keys();
            self.data_arc = Some(get_key_data_arc());
            if is_full && !res.aborted {
                mark_manual_full_sync();
            }
            let skipped_txt = if skipped > 0 {
                format!("，跳过 {skipped}")
            } else {
                String::new()
            };
            let verb = if res.aborted { "已终止" } else { "完成" };
            let msg = format!(
                "用量刷新{verb}：成功 {}，失败 {}{skipped_txt}",
                res.success, res.failed
            );
            if res.failed > 0 {
                toast("warn", msg);
            } else if res.aborted {
                toast("info", msg);
            } else {
                toast("success", msg);
            }
        }
        if let Some(res) = self.config_rx.lock().unwrap().take() {
            self.saving_config = false;
            match res {
                Ok(out) => {
                    self.data = out.data;
                    self.data_arc = Some(get_key_data_arc());
                    self.status = Some(out.status);
                    self.config_open = false;
                    toast("success", "网关配置已保存");
                }
                Err(e) => toast("error", e),
            }
        }
        let region_msg = self.region_rx.lock().unwrap().take();
        if let Some((kid, res)) = region_msg {
            self.saving_region = false;
            match res {
                Ok(out) => {
                    self.data = out.data;
                    self.data_arc = Some(get_key_data_arc());
                    self.status = Some(out.status);
                    let new_reg = self
                        .data
                        .keys
                        .iter()
                        .find(|k| k.id == kid)
                        .map(|k| k.region.clone())
                        .unwrap_or_default();
                    self.region_target_id = None;
                    toast("success", format!("区域已改为 {new_reg}，正在同步额度"));
                    self.sync_single(&kid);
                }
                Err(e) => toast("error", e),
            }
        }
        if let Some(res) = self.restart_rx.lock().unwrap().take() {
            self.restarting_ide = false;
            if !res.started {
                toast("warn", res.message);
            } else {
                toast("success", res.message);
                if let Some(ref mut st) = self.status {
                    st.need_restart = false;
                }
                self.restart_prompt = None;
            }
        }
        if let Some((kid, res)) = self.models_rx.lock().unwrap().take() {
            if self.models_target_id.as_deref() == Some(kid.as_str()) {
                self.models_loading = false;
                match res {
                    Ok(list) if !list.is_empty() => {
                        self.models_list = list;
                        self.models_error.clear();
                    }
                    Ok(_) => self.models_error = "官方没有返回任何可用模型".to_string(),
                    Err(e) => self.models_error = e,
                }
            }
        }
        if let Some(res) = self.export_single_rx.lock().unwrap().take() {
            match res {
                Ok(true) => toast("success", "已导出"),
                Ok(false) => {}
                Err(e) => toast("error", e),
            }
        }

        // 网关开启时每 2.5s 轮询统计，保证 RPM 与调用次数实时更新
        let poll_interval = Duration::from_millis(2500);
        if self.data.enabled {
            let need_poll = self
                .last_stats_poll
                .is_none_or(|t| t.elapsed() >= poll_interval);
            if need_poll {
                self.stats = get_gateway_stats();
                self.last_stats_poll = Some(Instant::now());
            }
            ctx.request_repaint_after(poll_interval);
        }

        if matches!(
            self.sort_field,
            KeySortField::Recent30 | KeySortField::Recent60
        ) && self
            .last_recent_fetch
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
        {
            self.refresh_recent_usage();
        }
    }

    // ============ 异步操作触发器 ============

    fn gateway_unsupported(&self) -> bool {
        self.capability
            .as_ref()
            .is_some_and(|c| !c.supports_key_gateway)
    }

    fn start_conflict_inspect(&mut self, origin: ConflictOrigin, key_id: Option<String>) {
        if self.inspecting_conflict {
            return;
        }
        self.inspecting_conflict = true;
        let out = self.conflict_rx.clone();
        spawn(async move {
            let conflict = inspect_gateway_conflict().await;
            *out.lock().unwrap() = Some((origin, key_id, conflict));
            repaint();
        });
    }

    fn run_enable_gateway(&mut self, key_id: Option<String>, force: bool) {
        if self.toggling_gateway || self.forcing_takeover {
            return;
        }
        if force {
            self.forcing_takeover = true;
        } else {
            self.toggling_gateway = true;
        }
        if let Some(ref kid) = key_id {
            self.busy_select.insert(kid.clone());
        }
        let out = self.toggle_rx.clone();
        spawn(async move {
            let res = enable_gateway(key_id.as_deref(), force).await;
            *out.lock().unwrap() = Some((true, key_id, force, res));
            repaint();
        });
    }

    fn run_disable_gateway(&mut self) {
        if self.toggling_gateway {
            return;
        }
        self.toggling_gateway = true;
        let out = self.toggle_rx.clone();
        spawn(async move {
            let res = disable_gateway().await;
            *out.lock().unwrap() = Some((false, None, false, res));
            repaint();
        });
    }

    fn run_select_key(&mut self, key_id: String) {
        if self.busy_select.contains(&key_id) {
            return;
        }
        self.busy_select.insert(key_id.clone());
        let out = self.select_rx.clone();
        spawn(async move {
            let res = select_key(&key_id).await;
            *out.lock().unwrap() = Some((key_id, res));
            repaint();
        });
    }

    fn sync_single(&mut self, key_id: &str) {
        if self.busy_sync.contains(key_id) {
            return;
        }
        let id = key_id.to_string();
        self.busy_sync.insert(id.clone());
        let out = self.sync_rx.clone();
        spawn(async move {
            let res = sync_key(&id).await;
            *out.lock().unwrap() = Some((id, res));
            repaint();
        });
    }

    fn sync_batch_targets(&mut self, targets: Vec<KeyEntry>) {
        if self.syncing_all || scheduler_snapshot().running {
            toast("info", "API Key 用量正在同步，请稍候");
            return;
        }
        let is_full = self.selected_ids.is_empty();
        let filtered: Vec<KeyEntry> = if is_full {
            targets
                .iter()
                .filter(|e| !should_skip_key_refresh(e))
                .cloned()
                .collect()
        } else {
            targets.clone()
        };
        let skipped = targets.len().saturating_sub(filtered.len());
        if filtered.is_empty() {
            toast(
                "info",
                if skipped > 0 {
                    format!("{skipped} 个 API Key 凭证已失效，已全部跳过")
                } else {
                    "没有可刷新的 API Key".to_string()
                },
            );
            return;
        }
        let ids: Vec<String> = filtered.into_iter().map(|e| e.id).collect();
        self.syncing_all = true;
        let out = self.sync_all_rx.clone();
        spawn(async move {
            let res = sync_keys_batch(ids, "manual").await;
            *out.lock().unwrap() = Some((is_full, skipped, res));
            repaint();
        });
    }

    fn open_models_modal(&mut self, key_id: String) {
        self.models_target_id = Some(key_id.clone());
        self.models_loading = true;
        self.models_error.clear();
        self.models_list.clear();
        let out = self.models_rx.clone();
        spawn(async move {
            let res = list_key_model_details(&key_id).await;
            *out.lock().unwrap() = Some((key_id, res));
            repaint();
        });
    }

    fn move_to_trash(&mut self, ids: Vec<String>, trashed: bool) {
        if ids.is_empty() {
            return;
        }
        match set_keys_trashed(&ids, trashed) {
            Ok(data) => {
                self.data = data;
                self.data_arc = Some(get_key_data_arc());
                self.clear_deleted_key_ui(&ids);
                toast(
                    "success",
                    if trashed {
                        format!("已将 {} 个 API Key 放入回收站", ids.len())
                    } else {
                        format!("已将 {} 个 API Key 移出回收站", ids.len())
                    },
                );
            }
            Err(e) => toast("error", e),
        }
    }

    fn request_remove_single(&mut self, entry: &KeyEntry, settings: &AppSettings) {
        let mask_key =
            settings.privacy_mode && settings.key_privacy_fields.iter().any(|f| f == "apiKey");
        let mask_note =
            settings.privacy_mode && settings.key_privacy_fields.iter().any(|f| f == "note");
        if !settings.confirm_before_delete_api_key {
            match delete_key(&entry.id) {
                Ok(data) => {
                    self.data = data;
                    self.data_arc = Some(get_key_data_arc());
                    self.clear_deleted_key_ui(&[entry.id.clone()]);
                    toast("success", "已删除");
                }
                Err(e) => toast("error", e),
            }
            return;
        }
        let n = display_note(entry.note.as_deref(), mask_note);
        let label = if n.is_empty() {
            display_key(&entry.key, mask_key)
        } else {
            n
        };
        let in_trash = self.trash_view;
        self.delete_confirm = Some(DeleteConfirm {
            ids: vec![entry.id.clone()],
            title: if in_trash {
                "彻底删除 API Key".to_string()
            } else {
                "删除 API Key".to_string()
            },
            content: if in_trash {
                format!("确认彻底删除 {label}？删除后无法恢复。")
            } else {
                format!("确认删除 {label}？此操作不可撤销；也可以先放入回收站。")
            },
            in_trash,
        });
    }

    fn request_remove_selected(&mut self, settings: &AppSettings) {
        if self.selected_ids.is_empty() {
            toast("info", "请先选择 API Key");
            return;
        }
        let ids = self.selected_ids.clone();
        if !settings.confirm_before_delete_api_key {
            self.execute_delete_ids(&ids);
            return;
        }
        let in_trash = self.trash_view;
        self.delete_confirm = Some(DeleteConfirm {
            ids: ids.clone(),
            title: if in_trash {
                format!("彻底删除 {} 个 API Key", ids.len())
            } else {
                format!("删除 {} 个 API Key", ids.len())
            },
            content: if in_trash {
                "删除后无法恢复。".to_string()
            } else {
                "删除后无法恢复；正在接管中使用的当前 Key 会被保护，不会删除。也可以先放入回收站。"
                    .to_string()
            },
            in_trash,
        });
    }

    fn execute_delete_ids(&mut self, ids: &[String]) {
        let mut deleted = Vec::new();
        let mut failed = 0usize;
        for id in ids {
            match delete_key(id) {
                Ok(_) => deleted.push(id.clone()),
                Err(_) => failed += 1,
            }
        }
        self.data = load_keys();
        self.data_arc = Some(get_key_data_arc());
        self.clear_deleted_key_ui(&deleted);
        let msg = if failed > 0 {
            format!("已删除 {} 个，失败 {failed} 个", deleted.len())
        } else {
            format!("已删除 {} 个", deleted.len())
        };
        toast(if failed > 0 { "warn" } else { "success" }, msg);
    }

    fn handle_select_key_click(&mut self, entry: KeyEntry) {
        if self.data.active_key_id.as_deref() == Some(entry.id.as_str())
            || self.busy_select.contains(&entry.id)
        {
            return;
        }
        if self.gateway_unsupported() {
            self.unsupported_modal_open = true;
            return;
        }
        if !self.data.enabled {
            self.start_conflict_inspect(ConflictOrigin::Select(entry.id.clone()), Some(entry.id));
            return;
        }
        self.gateway_confirm = Some(GatewayConfirm::SwitchKey(entry));
    }

    fn handle_toggle_gateway_click(&mut self, first_listed: Option<KeyEntry>) {
        let enabling = !self.data.enabled;
        if enabling && self.gateway_unsupported() {
            self.unsupported_modal_open = true;
            return;
        }
        if enabling && first_listed.is_none() {
            toast("warn", "请先添加 API Key");
            return;
        }
        if enabling {
            let kid = first_listed.as_ref().map(|k| k.id.clone());
            self.start_conflict_inspect(ConflictOrigin::Toggle, kid);
            return;
        }
        self.gateway_confirm = Some(GatewayConfirm::Toggle {
            enabling: false,
            entry: None,
        });
    }

    // ============ 筛选与排序计算 ============

    fn compute_lists(
        &self,
    ) -> (
        Vec<KeyEntry>,
        HashMap<String, usize>,
        HashMap<String, usize>,
        Vec<AccountGroup>,
        usize,
        HashSet<String>,
    ) {
        let in_trash = self.trash_view;
        let side_keys: Vec<KeyEntry> = self
            .data
            .keys
            .iter()
            .filter(|e| is_key_trashed(e) == in_trash)
            .cloned()
            .collect();

        let mut by_sub: HashMap<String, usize> = HashMap::new();
        for (tier, _) in SUBSCRIPTION_TIERS {
            by_sub.insert((*tier).to_string(), 0);
        }
        let mut by_status: HashMap<String, usize> = HashMap::new();
        for (st, _) in KEY_STATUS_OPTIONS {
            by_status.insert((*st).to_string(), 0);
        }
        for e in &side_keys {
            *by_sub.entry(key_tier(e)).or_insert(0) += 1;
            *by_status.entry(key_status_key(e).to_string()).or_insert(0) += 1;
        }

        // 批量查询命中
        let mut bq_matched: Option<HashSet<String>> = None;
        let mut bq_missing: HashSet<String> = HashSet::new();
        if !self.batch_query.is_empty() {
            let mut matched = HashSet::new();
            let mut hit = vec![false; self.batch_query.len()];
            for e in &side_keys {
                let txt = query_text_of(e, SearchScope::All);
                for (i, q) in self.batch_query.iter().enumerate() {
                    if txt.contains(q.as_str()) {
                        matched.insert(e.id.clone());
                        hit[i] = true;
                    }
                }
            }
            for (i, q) in self.batch_query.iter().enumerate() {
                if !hit[i] {
                    bq_missing.insert(q.clone());
                }
            }
            bq_matched = Some(matched);
        }

        let needle = self.search.trim().to_lowercase();
        let groups = sorted_key_groups(&self.data);
        let group_exists: HashSet<&str> = groups.iter().map(|g| g.id.as_str()).collect();
        let has_group_filter = !self.filter.group_ids.is_empty();

        let usage_min = parse_opt_f64(&self.filter.usage_min).map(|v| (v.min(100.0)) / 100.0);
        let usage_max = parse_opt_f64(&self.filter.usage_max).map(|v| (v.min(100.0)) / 100.0);
        let credit_min = parse_opt_f64(&self.filter.credit_min);
        let credit_max = parse_opt_f64(&self.filter.credit_max);
        let rem_min = parse_opt_f64(&self.filter.remaining_min);
        let rem_max = parse_opt_f64(&self.filter.remaining_max);
        let days_min = parse_opt_i64(&self.filter.days_min);
        let days_max = parse_opt_i64(&self.filter.days_max);
        let usage_ranged = usage_min.is_some() || usage_max.is_some();

        let mut matched: Vec<KeyEntry> = side_keys
            .into_iter()
            .filter(|e| {
                if let Some(ref bqm) = bq_matched {
                    if !bqm.contains(&e.id) {
                        return false;
                    }
                }
                if !needle.is_empty() && !query_text_of(e, self.search_scope).contains(&needle) {
                    return false;
                }
                if has_group_filter {
                    let mut has_valid = false;
                    let mut hit_group = false;
                    for gid in group_ids_of_key(e) {
                        if !group_exists.contains(gid.as_str()) {
                            continue;
                        }
                        has_valid = true;
                        if self.filter.group_ids.contains(&gid) {
                            hit_group = true;
                            break;
                        }
                    }
                    if !hit_group && !(!has_valid && self.filter.group_ids.contains(UNGROUPED_ID)) {
                        return false;
                    }
                }
                if !self.filter.subscriptions.is_empty()
                    && !self.filter.subscriptions.contains(&key_tier(e))
                {
                    return false;
                }
                if !self.filter.statuses.is_empty()
                    && !self.filter.statuses.contains(key_status_key(e))
                {
                    return false;
                }
                if usage_ranged {
                    let r = key_usage_ratio(e);
                    if usage_min.is_some_and(|mn| r < mn) || usage_max.is_some_and(|mx| r > mx) {
                        return false;
                    }
                }
                let total = e.total_credits.unwrap_or(0.0);
                if credit_min.is_some_and(|mn| total < mn)
                    || credit_max.is_some_and(|mx| total > mx)
                {
                    return false;
                }
                let remaining = (total - e.used_credits.unwrap_or(0.0)).max(0.0);
                if rem_min.is_some_and(|mn| remaining < mn)
                    || rem_max.is_some_and(|mx| remaining > mx)
                {
                    return false;
                }
                let days = key_days_remaining(e);
                if days_max.is_some_and(|mx| days.unwrap_or(i64::MAX) > mx) {
                    return false;
                }
                if days_min.is_some_and(|mn| days.unwrap_or(i64::MIN) < mn) {
                    return false;
                }
                if self.filter.created_from.is_some_and(|f| e.created_at < f)
                    || self.filter.created_to.is_some_and(|t| e.created_at > t)
                {
                    return false;
                }
                true
            })
            .collect();

        let active_id = self.data.active_key_id.as_deref();
        let sort_field = self.sort_field;
        let sort_dir = self.sort_dir;
        let recent = &self.recent_usage;

        matched.sort_by(|a, b| {
            let a_active = active_id == Some(a.id.as_str());
            let b_active = active_id == Some(b.id.as_str());
            if a_active != b_active {
                return if b_active {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Less
                };
            }

            let ord = match sort_field {
                KeySortField::Email => {
                    let ea = a.email.as_deref().unwrap_or("");
                    let eb = b.email.as_deref().unwrap_or("");
                    match (ea.is_empty(), eb.is_empty()) {
                        (true, false) => std::cmp::Ordering::Greater,
                        (false, true) => std::cmp::Ordering::Less,
                        (true, true) => std::cmp::Ordering::Equal,
                        (false, false) => {
                            let c = ea.to_lowercase().cmp(&eb.to_lowercase());
                            if sort_dir == SortDir::Asc {
                                c
                            } else {
                                c.reverse()
                            }
                        }
                    }
                }
                _ => {
                    let val_of = |e: &KeyEntry| -> Option<f64> {
                        match sort_field {
                            KeySortField::CreatedAt => Some(e.created_at as f64),
                            KeySortField::Usage => {
                                e.total_credits.filter(|&t| t > 0.0).map(|_| key_usage_ratio(e))
                            }
                            KeySortField::UsedCredits => e
                                .total_credits
                                .filter(|&t| t > 0.0)
                                .map(|_| e.used_credits.unwrap_or(0.0)),
                            KeySortField::RemainingCredits => e
                                .total_credits
                                .filter(|&t| t > 0.0)
                                .map(|t| t - e.used_credits.unwrap_or(0.0)),
                            KeySortField::Recent30 => recent
                                .get(&format!("key:{}", e.id))
                                .map(|r| r.m30),
                            KeySortField::Recent60 => recent
                                .get(&format!("key:{}", e.id))
                                .map(|r| r.m60),
                            KeySortField::Reset => key_days_remaining(e).map(|d| d as f64),
                            KeySortField::Email => None,
                        }
                    };
                    match (val_of(a), val_of(b)) {
                        (None, Some(_)) => std::cmp::Ordering::Greater,
                        (Some(_), None) => std::cmp::Ordering::Less,
                        (None, None) => std::cmp::Ordering::Equal,
                        (Some(va), Some(vb)) => {
                            let c = va.partial_cmp(&vb).unwrap_or(std::cmp::Ordering::Equal);
                            if sort_dir == SortDir::Asc {
                                c
                            } else {
                                c.reverse()
                            }
                        }
                    }
                }
            };
            if ord != std::cmp::Ordering::Equal {
                ord
            } else {
                b.created_at.cmp(&a.created_at)
            }
        });

        let batch_hits = self.batch_query.len().saturating_sub(bq_missing.len());
        (matched, by_sub, by_status, groups, batch_hits, bq_missing)
    }

    fn toggle_select(&mut self, id: &str, shift_held: bool, visible: &[KeyEntry]) {
        let already = self.selected_ids.iter().any(|s| s == id);
        let checked = !already;
        if shift_held {
            if let Some(ref anchor) = self.last_clicked_id.clone() {
                if let (Some(i1), Some(i2)) = (
                    visible.iter().position(|e| e.id == *anchor),
                    visible.iter().position(|e| e.id == id),
                ) {
                    let (lo, hi) = if i1 <= i2 { (i1, i2) } else { (i2, i1) };
                    let mut set: HashSet<String> = self.selected_ids.iter().cloned().collect();
                    for item in &visible[lo..=hi] {
                        if checked {
                            set.insert(item.id.clone());
                        } else {
                            set.remove(&item.id);
                        }
                    }
                    self.selected_ids = set.into_iter().collect();
                    self.last_clicked_id = Some(id.to_string());
                    return;
                }
            }
        }
        if checked {
            if !already {
                self.selected_ids.push(id.to_string());
            }
        } else {
            self.selected_ids.retain(|s| s != id);
        }
        self.last_clicked_id = Some(id.to_string());
    }

    // ============ 主渲染入口 ============

    pub fn show(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        self.ensure_init();
        let ctx = ui.ctx().clone();
        self.sync_store_snapshot();
        self.poll_async(&ctx);

        let settings = get_settings();
        let palette = shared.palette;
        let mask_key =
            settings.privacy_mode && settings.key_privacy_fields.iter().any(|f| f == "apiKey");
        let mask_email =
            settings.privacy_mode && settings.key_privacy_fields.iter().any(|f| f == "email");
        let mask_note =
            settings.privacy_mode && settings.key_privacy_fields.iter().any(|f| f == "note");
        let mask_group =
            settings.privacy_mode && settings.key_privacy_fields.iter().any(|f| f == "group");

        let (filtered_keys, by_sub, by_status, groups, batch_hits, batch_missing) =
            self.compute_lists();

        // Ctrl/Cmd + A 全选当前筛选结果（非输入框聚焦时）
        if !ctx.egui_wants_keyboard_input()
            && !filtered_keys.is_empty()
            && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A))
        {
            let mut set: HashSet<String> = self.selected_ids.iter().cloned().collect();
            for k in &filtered_keys {
                set.insert(k.id.clone());
            }
            self.selected_ids = set.into_iter().collect();
        }

        let first_listed_key = filtered_keys
            .first()
            .or_else(|| self.data.keys.first())
            .cloned();

        // 1. 顶部网关接管卡片
        self.render_gateway_card(ui, palette, mask_key, mask_note, first_listed_key);
        ui.add_space(12.0);

        // 2. 工具栏与统计筛选栏
        let batch_targets = self.resolve_batch_targets(&filtered_keys);
        self.render_toolbars(
            ui,
            shared,
            &settings,
            &filtered_keys,
            &batch_targets,
            &by_sub,
            &by_status,
            batch_hits,
            &batch_missing,
        );

        // 3. 展开的筛选面板 / 分组面板
        if self.filter_open {
            ui.add_space(8.0);
            self.render_filter_panel(ui, palette, &by_sub, &by_status, filtered_keys.len());
        }
        if self.group_open {
            ui.add_space(8.0);
            self.render_group_panel(ui, shared, &groups, filtered_keys.len(), mask_group);
        }

        ui.add_space(10.0);

        // 4. Key 卡片区（card / compact / list）
        let trashed_count = self.data.keys.iter().filter(|k| is_key_trashed(k)).count();
        let live_count = self.data.keys.len().saturating_sub(trashed_count);
        if filtered_keys.is_empty() {
            section_card(ui, palette, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.add_space(36.0);
                    if self.trash_view {
                        let desc = if trashed_count > 0 {
                            "回收站里没有符合条件的 Key"
                        } else {
                            "回收站是空的"
                        };
                        ui.label(RichText::new(desc).color(palette.text_muted));
                        ui.add_space(10.0);
                        if ui.button("返回 API Key 列表").clicked() {
                            self.trash_view = false;
                            self.selected_ids.clear();
                        }
                    } else {
                        let desc = if live_count > 0 {
                            "没有匹配的 Key"
                        } else {
                            "还没有 API Key，请先添加"
                        };
                        ui.label(RichText::new(desc).color(palette.text_muted));
                    }
                    ui.add_space(36.0);
                });
            });
        } else {
            self.render_key_grid(
                ui,
                shared,
                &settings,
                &filtered_keys,
                &groups,
                mask_key,
                mask_email,
                mask_note,
                mask_group,
            );
        }

        // 5. 抽屉与视图本地弹窗
        self.render_detail_drawer(&ctx, shared, &settings, mask_key, mask_email, mask_note);
        self.render_edit_note_modal(&ctx, palette);
        self.render_region_modal(&ctx, palette, mask_key);
        self.render_models_modal(&ctx, palette, mask_key);
        self.render_batch_query_modal(&ctx, palette);
        self.render_delete_confirm_modal(&ctx, palette);
        self.render_config_modal(&ctx, palette);
        self.render_gateway_confirm_modal(&ctx, palette, mask_key, mask_note);
        self.render_conflict_modal(&ctx, palette);
        self.render_restart_modal(&ctx, palette, mask_key, mask_note);
        self.render_unsupported_modal(&ctx, palette);

        self.gateway_history
            .show(&ctx, shared, "key_gateway_history_modal_view");
        self.kiro_cli
            .show(&ctx, shared, "key_cli_connect_modal_view");
    }

    fn resolve_batch_targets(&self, filtered_keys: &[KeyEntry]) -> Vec<KeyEntry> {
        if self.selected_ids.is_empty() {
            return filtered_keys.to_vec();
        }
        let sel: HashSet<&str> = self.selected_ids.iter().map(String::as_str).collect();
        let mut out: Vec<KeyEntry> = filtered_keys
            .iter()
            .filter(|e| sel.contains(e.id.as_str()))
            .cloned()
            .collect();
        let shown: HashSet<String> = out.iter().map(|e| e.id.clone()).collect();
        for e in &self.data.keys {
            if sel.contains(e.id.as_str())
                && !shown.contains(&e.id)
                && is_key_trashed(e) == self.trash_view
            {
                out.push(e.clone());
            }
        }
        out
    }

    fn render_gateway_card(
        &mut self,
        ui: &mut egui::Ui,
        palette: &ThemePalette,
        mask_key: bool,
        mask_note: bool,
        first_listed_key: Option<KeyEntry>,
    ) {
        let tint = Color32::from_rgba_unmultiplied(
            palette.primary.r(),
            palette.primary.g(),
            palette.primary.b(),
            14,
        );
        let stroke_col = Color32::from_rgba_unmultiplied(
            palette.primary.r(),
            palette.primary.g(),
            palette.primary.b(),
            90,
        );
        Frame::new()
            .fill(tint)
            .stroke(Stroke::new(1.0, stroke_col))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("🔑 API Key 接管").size(16.0).strong());
                            let (badge_txt, badge_col) = if self
                                .status
                                .as_ref()
                                .is_some_and(|s| s.ide_taken_over)
                            {
                                ("运行中", palette.success)
                            } else if self.data.enabled {
                                ("启动中", palette.warning)
                            } else {
                                ("未开启", palette.text_muted)
                            };
                            badge_pill(ui, badge_txt, badge_col);

                            if self
                                .status
                                .as_ref()
                                .is_some_and(|s| s.endpoints_hijacked)
                            {
                                let r = ui.horizontal(|ui| {
                                    badge_pill(ui, "端点被回写，已自动恢复", palette.warning);
                                }).response;
                                r.on_hover_text("Kiro IDE 把 settings.json 里的端点改回去了，应用已自动改写回本地网关。若该提示长期不消失，请检查该文件是否可写。");
                            }
                        });

                        let active_entry = if self.data.enabled {
                            self.data
                                .active_key_id
                                .as_deref()
                                .and_then(|id| self.data.keys.iter().find(|k| k.id == id))
                        } else {
                            None
                        };
                        let cur_label = match active_entry {
                            Some(e) => {
                                let n = display_note(e.note.as_deref(), mask_note);
                                if n.is_empty() {
                                    display_key(&e.key, mask_key)
                                } else {
                                    n
                                }
                            }
                            None => "未选择 Key".to_string(),
                        };
                        let cur_region = active_entry
                            .map(|e| e.region.as_str())
                            .or_else(|| self.status.as_ref().map(|s| s.region.as_str()))
                            .filter(|s| !s.is_empty())
                            .unwrap_or(DEFAULT_REGION);
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "当前：{cur_label} · {cur_region} · KRS {} / CPS {}",
                                self.data.ports.krs, self.data.ports.cps
                            ))
                            .size(13.0),
                        );
                        ui.label(
                            RichText::new(
                                "API Key 不会替换 IDE 登录账号；开启后仅将 AI 请求额度切换为当前 Key。默认端口为 KRS 19830 / CPS 19831。",
                            )
                            .size(11.5)
                            .color(palette.text_muted),
                        );
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let busy = self.toggling_gateway || self.inspecting_conflict;
                        let port_btn = ui
                            .add_enabled(
                                !self.data.enabled && !busy,
                                egui::Button::new("⚙ 本地端口"),
                            )
                            .on_disabled_hover_text("关闭接管后才能修改")
                            .on_hover_text("配置本地网关端口");
                        if port_btn.clicked() {
                            self.config_krs = self.data.ports.krs;
                            self.config_cps = self.data.ports.cps;
                            self.config_open = true;
                        }

                        let toggle_btn = if self.data.enabled {
                            egui::Button::new(RichText::new("⏻ 关闭网关").color(Color32::WHITE))
                                .fill(palette.danger)
                        } else {
                            egui::Button::new("⏻ 开启网关")
                        };
                        if ui.add_enabled(!busy, toggle_btn).clicked() {
                            self.handle_toggle_gateway_click(first_listed_key);
                        }
                        if busy {
                            ui.spinner();
                        }
                    });
                });

                if self.gateway_unsupported() {
                    ui.add_space(10.0);
                    let ver = self
                        .capability
                        .as_ref()
                        .and_then(|c| c.version.as_deref())
                        .unwrap_or("(未知版本)");
                    alert_box(
                        ui,
                        palette,
                        palette.warning,
                        "当前 Kiro 版本不支持本地网关",
                        Some(&format!(
                            "检测到 Kiro {ver}，当前版本不支持本地网关。请升级 Kiro 到 0.12.xxx 及以上版本后再使用。"
                        )),
                    );
                    if ui.link("前往 Kiro 官网下载新版本 →").clicked() {
                        let _ = open::that(KIRO_DOWNLOAD_URL);
                    }
                }
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_toolbars(
        &mut self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        filtered_keys: &[KeyEntry],
        batch_targets: &[KeyEntry],
        _by_sub: &HashMap<String, usize>,
        by_status: &HashMap<String, usize>,
        batch_hits: usize,
        batch_missing: &HashSet<String>,
    ) {
        let palette = shared.palette;

        // 第一行：批量查询 + 搜索 + 添加/导入/导出
        ui.horizontal_wrapped(|ui| {
            let bq_btn = if !self.batch_query.is_empty() {
                primary_button("🔍 批量查询", palette)
            } else {
                egui::Button::new("🔍 批量查询")
            };
            if ui.add(bq_btn).on_hover_text("按多行关键字批量筛选").clicked() {
                self.batch_query_text = self.batch_query.join("\n");
                self.batch_query_open = true;
            }

            egui::ComboBox::from_id_salt("keys_search_scope")
                .selected_text(self.search_scope.label())
                .width(105.0)
                .show_ui(ui, |ui| {
                    for scope in [
                        SearchScope::All,
                        SearchScope::Key,
                        SearchScope::Email,
                        SearchScope::Note,
                    ] {
                        ui.selectable_value(&mut self.search_scope, scope, scope.label());
                    }
                });

            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .desired_width(210.0)
                    .hint_text(self.search_scope.placeholder()),
            );
            if !self.search.is_empty() && ui.small_button("✕").clicked() {
                self.search.clear();
            }

            if !self.batch_query.is_empty() {
                let tag = if batch_missing.is_empty() {
                    format!("批量 {} · 命中 {}", self.batch_query.len(), batch_hits)
                } else {
                    format!(
                        "批量 {} · 命中 {} / 未中 {}",
                        self.batch_query.len(),
                        batch_hits,
                        batch_missing.len()
                    )
                };
                badge_pill(
                    ui,
                    &tag,
                    if batch_missing.is_empty() {
                        palette.success
                    } else {
                        palette.warning
                    },
                );
                if ui.small_button("编辑").clicked() {
                    self.batch_query_text = self.batch_query.join("\n");
                    self.batch_query_open = true;
                }
                if ui.small_button("清除").clicked() {
                    self.batch_query.clear();
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(!self.data.keys.is_empty(), egui::Button::new("📤 导出"))
                    .clicked()
                {
                    shared.push(UiAction::OpenKeyModal(KeyModalRequest::Export(
                        self.selected_ids.clone(),
                    )));
                }
                if ui.button("📥 导入").clicked() {
                    shared.push(UiAction::OpenKeyModal(KeyModalRequest::Import));
                }
                if ui.add(primary_button("＋ 添加 API Key", palette)).clicked() {
                    shared.push(UiAction::OpenKeyModal(KeyModalRequest::Add));
                }
            });
        });

        ui.add_space(6.0);

        // 第二行：统计计数 + 筛选/分组/排序/刷新/隐私/展示形态/回收站/批量操作/全选
        let normal_cnt = by_status.get("normal").copied().unwrap_or(0);
        let error_cnt = by_status.get("error").copied().unwrap_or(0);
        let filter_cnt = self.filter.active_panel_count();
        let group_cnt = self.filter.group_ids.len();
        let trashed_cnt = self.data.keys.iter().filter(|k| is_key_trashed(k)).count();

        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!("共 {} 个 API Key", filtered_keys.len()))
                    .size(12.0)
                    .color(palette.text_muted),
            );
            if normal_cnt > 0 {
                badge_pill(ui, &format!("正常 {normal_cnt}"), palette.success);
            }
            if error_cnt > 0 {
                badge_pill(ui, &format!("异常 {error_cnt}"), palette.danger);
            }
            if filter_cnt > 0
                && ui
                    .small_button(format!("筛选中 {filter_cnt} 项 ✕"))
                    .on_hover_text("重置筛选条件")
                    .clicked()
            {
                self.filter.reset_panel();
            }

            // 筛选
            let filter_lbl = if filter_cnt > 0 {
                format!("🔽 筛选 ({filter_cnt})")
            } else {
                "🔽 筛选".to_string()
            };
            let filter_btn = if filter_cnt > 0 || self.filter_open {
                primary_button(filter_lbl, palette)
            } else {
                egui::Button::new(filter_lbl)
            };
            if ui.add(filter_btn).clicked() {
                self.filter_open = !self.filter_open;
                if self.filter_open {
                    self.group_open = false;
                }
            }

            // 分组
            let group_lbl = if group_cnt > 0 {
                format!("🗂 分组 ({group_cnt})")
            } else {
                "🗂 分组".to_string()
            };
            let group_btn = if group_cnt > 0 || self.group_open {
                primary_button(group_lbl, palette)
            } else {
                egui::Button::new(group_lbl)
            };
            if ui.add(group_btn).clicked() {
                self.group_open = !self.group_open;
                if self.group_open {
                    self.filter_open = false;
                }
            }

            // 排序菜单
            let sort_lbl = format!(
                "↕ {}{}",
                self.sort_field.label(),
                self.sort_dir.label()
            );
            let sort_resp = ui.button(sort_lbl);
            egui::Popup::menu(&sort_resp)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    ui.set_min_width(180.0);
                    for &field in KeySortField::ALL {
                        let active_field = self.sort_field == field;
                        ui.horizontal(|ui| {
                            if ui
                                .selectable_label(active_field, field.label())
                                .clicked()
                            {
                                self.sort_field = field;
                                self.sort_dir = SortDir::Desc;
                                self.save_sort_pref();
                                if matches!(field, KeySortField::Recent30 | KeySortField::Recent60)
                                {
                                    self.refresh_recent_usage();
                                }
                                ui.close();
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .selectable_label(
                                            active_field && self.sort_dir == SortDir::Asc,
                                            "升",
                                        )
                                        .clicked()
                                    {
                                        self.sort_field = field;
                                        self.sort_dir = SortDir::Asc;
                                        self.save_sort_pref();
                                        if matches!(
                                            field,
                                            KeySortField::Recent30 | KeySortField::Recent60
                                        ) {
                                            self.refresh_recent_usage();
                                        }
                                        ui.close();
                                    }
                                    if ui
                                        .selectable_label(
                                            active_field && self.sort_dir == SortDir::Desc,
                                            "降",
                                        )
                                        .clicked()
                                    {
                                        self.sort_field = field;
                                        self.sort_dir = SortDir::Desc;
                                        self.save_sort_pref();
                                        if matches!(
                                            field,
                                            KeySortField::Recent30 | KeySortField::Recent60
                                        ) {
                                            self.refresh_recent_usage();
                                        }
                                        ui.close();
                                    }
                                },
                            );
                        });
                    }
                });

            // 刷新用量/积分
            let sched = scheduler_snapshot();
            let syncing = self.syncing_all || sched.running;
            if syncing {
                let prog = if sched.running && sched.total > 0 {
                    format!("⟳ 刷新中 ({}/{})", sched.done, sched.total)
                } else {
                    "⟳ 刷新中…".to_string()
                };
                ui.add_enabled(false, egui::Button::new(prog));
                if sched.running {
                    let cancel_lbl = if sched.aborting {
                        "停止中…"
                    } else {
                        "终止"
                    };
                    if ui
                        .add_enabled(!sched.aborting, egui::Button::new(cancel_lbl))
                        .clicked()
                    {
                        cancel_sync();
                    }
                }
            } else {
                let suffix = if self.selected_ids.is_empty() {
                    String::new()
                } else {
                    format!("（{}个）", self.selected_ids.len())
                };
                if ui.button(format!("🔄 刷新用量/积分{suffix}")).clicked() {
                    self.sync_batch_targets(batch_targets.to_vec());
                }
            }

            // 隐私打码开关与字段设置
            let priv_btn = if settings.privacy_mode {
                primary_button("🙈 隐私打码", palette)
            } else {
                egui::Button::new("👁 隐私打码")
            };
            let priv_resp = ui.add(priv_btn);
            if priv_resp.clicked() {
                set_settings(json!({ "privacyMode": !settings.privacy_mode }));
                shared.push(UiAction::ApplyThemeSettings);
            }
            priv_resp.context_menu(|ui| {
                ui.label(RichText::new("API Key 隐私打码字段").strong());
                ui.separator();
                let mut fields = settings.key_privacy_fields.clone();
                let mut changed = false;
                for (key, label) in [
                    ("apiKey", "API Key"),
                    ("email", "邮箱"),
                    ("note", "备注"),
                    ("group", "分组名"),
                ] {
                    let mut on = fields.iter().any(|f| f == key);
                    if ui.checkbox(&mut on, label).changed() {
                        changed = true;
                        if on {
                            if !fields.iter().any(|f| f == key) {
                                fields.push(key.to_string());
                            }
                        } else {
                            fields.retain(|f| f != key);
                        }
                    }
                }
                if changed {
                    set_settings(json!({ "keyPrivacyFields": fields }));
                    shared.push(UiAction::ApplyThemeSettings);
                }
            });

            // 展示形态（卡片 / 紧凑 / 列表）
            let cur_mode = settings.key_display_mode.as_str();
            let mode_label = match cur_mode {
                "compact" => "紧凑",
                "list" => "列表",
                _ => "卡片",
            };
            egui::ComboBox::from_id_salt("keys_display_mode")
                .selected_text(format!("视图: {mode_label}"))
                .width(92.0)
                .show_ui(ui, |ui| {
                    for (val, lbl) in [("card", "卡片"), ("compact", "紧凑"), ("list", "列表")] {
                        if ui.selectable_label(cur_mode == val, lbl).clicked() {
                            set_settings(json!({ "keyDisplayMode": val }));
                            shared.push(UiAction::ApplyThemeSettings);
                        }
                    }
                });

            // 回收站开关
            if trashed_cnt > 0 || self.trash_view {
                let trash_lbl = format!("🗑 回收站 ({trashed_cnt})");
                let btn = if self.trash_view {
                    primary_button(trash_lbl, palette)
                } else {
                    egui::Button::new(trash_lbl)
                };
                if ui.add(btn).clicked() {
                    self.trash_view = !self.trash_view;
                    self.selected_ids.clear();
                }
            }

            // 批量操作与删除
            if !self.selected_ids.is_empty() {
                if self.trash_view {
                    if ui
                        .button(format!("↩ 移出回收站（{}个）", self.selected_ids.len()))
                        .clicked()
                    {
                        let ids = self.selected_ids.clone();
                        self.move_to_trash(ids, false);
                    }
                } else {
                    let batch_resp = ui.button(format!(
                        "批量操作（{}个） ▾",
                        self.selected_ids.len()
                    ));
                    egui::Popup::menu(&batch_resp).show(|ui| {
                        if ui.button("⚡ 批量测活").clicked() {
                            shared.push(UiAction::OpenKeyModal(KeyModalRequest::BatchTest(
                                batch_targets.iter().map(|k| k.id.clone()).collect(),
                            )));
                            ui.close();
                        }
                        if ui.button("🌿 批量获取模型").clicked() {
                            shared.push(UiAction::OpenKeyModal(KeyModalRequest::BatchModels(
                                batch_targets.iter().map(|k| k.id.clone()).collect(),
                            )));
                            ui.close();
                        }
                        if ui.button("✎ 批量设置备注").clicked() {
                            shared.push(UiAction::OpenKeyModal(KeyModalRequest::BatchNote(
                                self.selected_ids.clone(),
                            )));
                            ui.close();
                        }
                        if ui.button("🗂 批量设置分组").clicked() {
                            shared.push(UiAction::OpenKeyModal(KeyModalRequest::GroupPicker(
                                self.selected_ids.clone(),
                            )));
                            ui.close();
                        }
                    });
                }

                let del_lbl = if self.trash_view {
                    format!("🗑 彻底删除（{}个）", self.selected_ids.len())
                } else {
                    format!("🗑 删除（{}个）", self.selected_ids.len())
                };
                if ui
                    .button(RichText::new(del_lbl).color(palette.danger))
                    .clicked()
                {
                    self.request_remove_selected(settings);
                }
            }

            // 全选 & 清空
            let sel_set: HashSet<&str> = self.selected_ids.iter().map(String::as_str).collect();
            let all_vis = !filtered_keys.is_empty()
                && filtered_keys.iter().all(|k| sel_set.contains(k.id.as_str()));
            let mut chk = all_vis;
            if ui
                .add_enabled(!filtered_keys.is_empty(), egui::Checkbox::new(&mut chk, "全选"))
                .changed()
            {
                let vis_ids: HashSet<String> = filtered_keys.iter().map(|k| k.id.clone()).collect();
                if chk {
                    let mut next: HashSet<String> = self.selected_ids.iter().cloned().collect();
                    next.extend(vis_ids);
                    self.selected_ids = next.into_iter().collect();
                } else {
                    self.selected_ids.retain(|id| !vis_ids.contains(id));
                }
            }
            if !self.selected_ids.is_empty() {
                ui.label(
                    RichText::new(format!("已选 {}", self.selected_ids.len()))
                        .size(12.0)
                        .color(palette.text_muted),
                );
                if ui.small_button("清空").clicked() {
                    self.selected_ids.clear();
                }
            }
        });
    }

    fn render_filter_panel(
        &mut self,
        ui: &mut egui::Ui,
        palette: &ThemePalette,
        by_sub: &HashMap<String, usize>,
        by_status: &HashMap<String, usize>,
        matched_count: usize,
    ) {
        section_card(ui, palette, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("筛选条件").strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("收起").clicked() {
                        self.filter_open = false;
                    }
                    if ui.small_button("重置筛选").clicked() {
                        self.filter.reset_panel();
                    }
                    ui.label(
                        RichText::new(format!("命中 {matched_count} 个 API Key"))
                            .size(12.0)
                            .color(palette.text_muted),
                    );
                });
            });
            ui.separator();

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("订阅：").color(palette.text_muted));
                for (tier, label) in SUBSCRIPTION_TIERS {
                    let cnt = by_sub.get(*tier).copied().unwrap_or(0);
                    let on = self.filter.subscriptions.contains(*tier);
                    let resp = crate::ui::widgets::chip_toggle(
                        ui,
                        palette,
                        &format!("{label} ({cnt})"),
                        on,
                    );
                    if resp.clicked() {
                        if on {
                            self.filter.subscriptions.remove(*tier);
                        } else {
                            self.filter.subscriptions.insert((*tier).to_string());
                        }
                    }
                }
            });
            ui.add_space(4.0);

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("状态：").color(palette.text_muted));
                for (st, label) in KEY_STATUS_OPTIONS {
                    let cnt = by_status.get(*st).copied().unwrap_or(0);
                    let on = self.filter.statuses.contains(*st);
                    if crate::ui::widgets::chip_toggle(
                        ui,
                        palette,
                        &format!("{label} ({cnt})"),
                        on,
                    )
                    .clicked()
                    {
                        if on {
                            self.filter.statuses.remove(*st);
                        } else {
                            self.filter.statuses.insert((*st).to_string());
                        }
                    }
                }
            });
            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("使用量 (%)：").color(palette.text_muted));
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter.usage_min)
                        .desired_width(54.0)
                        .hint_text("min"),
                );
                ui.label("-");
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter.usage_max)
                        .desired_width(54.0)
                        .hint_text("max"),
                );
                ui.add_space(10.0);

                ui.label(RichText::new("总积分：").color(palette.text_muted));
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter.credit_min)
                        .desired_width(64.0)
                        .hint_text("min"),
                );
                ui.label("-");
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter.credit_max)
                        .desired_width(64.0)
                        .hint_text("max"),
                );
                ui.add_space(10.0);

                ui.label(RichText::new("剩余积分：").color(palette.text_muted));
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter.remaining_min)
                        .desired_width(64.0)
                        .hint_text("min"),
                );
                ui.label("-");
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter.remaining_max)
                        .desired_width(64.0)
                        .hint_text("max"),
                );
                ui.add_space(10.0);

                ui.label(RichText::new("重置剩余(天)：").color(palette.text_muted));
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter.days_min)
                        .desired_width(52.0)
                        .hint_text("min"),
                );
                ui.label("-");
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter.days_max)
                        .desired_width(52.0)
                        .hint_text("max"),
                );
            });
            ui.add_space(4.0);

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("导入时间：").color(palette.text_muted));
                let r_from = ui.add(
                    egui::TextEdit::singleline(&mut self.filter.created_from_text)
                        .desired_width(96.0)
                        .hint_text("YYYY-MM-DD"),
                );
                ui.label("-");
                let r_to = ui.add(
                    egui::TextEdit::singleline(&mut self.filter.created_to_text)
                        .desired_width(96.0)
                        .hint_text("YYYY-MM-DD"),
                );
                if r_from.changed() {
                    self.filter.created_from =
                        parse_date_ms(&self.filter.created_from_text, false);
                }
                if r_to.changed() {
                    self.filter.created_to = parse_date_ms(&self.filter.created_to_text, true);
                }
                let now = Local::now();
                if ui.small_button("今天").clicked() {
                    let s = now.format("%Y-%m-%d").to_string();
                    self.filter.created_from_text = s.clone();
                    self.filter.created_to_text = s;
                    self.filter.created_from =
                        parse_date_ms(&self.filter.created_from_text, false);
                    self.filter.created_to = parse_date_ms(&self.filter.created_to_text, true);
                }
                if ui.small_button("近7天").clicked() {
                    let from = (now - ChronoDuration::days(6))
                        .format("%Y-%m-%d")
                        .to_string();
                    let to = now.format("%Y-%m-%d").to_string();
                    self.filter.created_from_text = from;
                    self.filter.created_to_text = to;
                    self.filter.created_from =
                        parse_date_ms(&self.filter.created_from_text, false);
                    self.filter.created_to = parse_date_ms(&self.filter.created_to_text, true);
                }
                if ui.small_button("近30天").clicked() {
                    let from = (now - ChronoDuration::days(29))
                        .format("%Y-%m-%d")
                        .to_string();
                    let to = now.format("%Y-%m-%d").to_string();
                    self.filter.created_from_text = from;
                    self.filter.created_to_text = to;
                    self.filter.created_from =
                        parse_date_ms(&self.filter.created_from_text, false);
                    self.filter.created_to = parse_date_ms(&self.filter.created_to_text, true);
                }
                if (self.filter.created_from.is_some() || self.filter.created_to.is_some())
                    && ui.small_button("清除日期").clicked()
                {
                    self.filter.created_from = None;
                    self.filter.created_to = None;
                    self.filter.created_from_text.clear();
                    self.filter.created_to_text.clear();
                }
            });
        });
    }

    fn render_group_panel(
        &mut self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        groups: &[AccountGroup],
        matched_count: usize,
        mask_group: bool,
    ) {
        let palette = shared.palette;
        let counts = count_keys_by_group(&self.data, groups);
        section_card(ui, palette, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("分组筛选").strong());
                ui.label(
                    RichText::new("点击分组按其筛选，可多选")
                        .size(12.0)
                        .color(palette.text_muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("收起").clicked() {
                        self.group_open = false;
                    }
                    if ui.small_button("⚙ 管理分组").clicked() {
                        self.group_open = false;
                        shared.push(UiAction::OpenKeyModal(KeyModalRequest::GroupManage));
                    }
                    if !self.filter.group_ids.is_empty() && ui.small_button("清除分组筛选").clicked()
                    {
                        self.filter.group_ids.clear();
                    }
                    ui.label(
                        RichText::new(format!("命中 {matched_count} 个 Key"))
                            .size(12.0)
                            .color(palette.text_muted),
                    );
                });
            });
            ui.separator();

            ui.horizontal_wrapped(|ui| {
                if groups.is_empty() {
                    ui.label(
                        RichText::new("还没有分组，点右上角「管理分组」新建")
                            .color(palette.text_muted),
                    );
                }
                for g in groups {
                    let cnt = counts.get(&g.id).copied().unwrap_or(0);
                    let on = self.filter.group_ids.contains(&g.id);
                    let gname = if mask_group { "***" } else { g.name.as_str() };
                    if crate::ui::widgets::chip_toggle(
                        ui,
                        palette,
                        &format!("{gname} ({cnt})"),
                        on,
                    )
                    .clicked()
                    {
                        if on {
                            self.filter.group_ids.remove(&g.id);
                        } else {
                            self.filter.group_ids.insert(g.id.clone());
                        }
                    }
                }
                let ungrouped_cnt = counts.get(UNGROUPED_ID).copied().unwrap_or(0);
                let un_on = self.filter.group_ids.contains(UNGROUPED_ID);
                if crate::ui::widgets::chip_toggle(
                    ui,
                    palette,
                    &format!("未分组 ({ungrouped_cnt})"),
                    un_on,
                )
                .clicked()
                {
                    if un_on {
                        self.filter.group_ids.remove(UNGROUPED_ID);
                    } else {
                        self.filter.group_ids.insert(UNGROUPED_ID.to_string());
                    }
                }
            });
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_key_grid(
        &mut self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        filtered_keys: &[KeyEntry],
        groups: &[AccountGroup],
        mask_key: bool,
        mask_email: bool,
        mask_note: bool,
        mask_group: bool,
    ) {
        let mode = settings.key_display_mode.as_str();
        let avail_w = ui.available_width();
        let cols = if mode == "list" {
            1
        } else {
            ((avail_w / 355.0).floor() as usize).max(1)
        };

        let sel_set: HashSet<String> = self.selected_ids.iter().cloned().collect();
        let shift_held = ui.input(|i| i.modifiers.shift);

        for chunk in filtered_keys.chunks(cols) {
            if cols == 1 {
                for entry in chunk {
                    ui.push_id(&entry.id, |ui| {
                        self.render_single_card(
                            ui,
                            shared,
                            settings,
                            entry,
                            filtered_keys,
                            groups,
                            &sel_set,
                            shift_held,
                            mode,
                            mask_key,
                            mask_email,
                            mask_note,
                            mask_group,
                        );
                    });
                    ui.add_space(8.0);
                }
            } else {
                ui.columns(cols, |columns| {
                    for (col_idx, entry) in chunk.iter().enumerate() {
                        columns[col_idx].push_id(&entry.id, |ui| {
                            self.render_single_card(
                                ui,
                                shared,
                                settings,
                                entry,
                                filtered_keys,
                                groups,
                                &sel_set,
                                shift_held,
                                mode,
                                mask_key,
                                mask_email,
                                mask_note,
                                mask_group,
                            );
                        });
                    }
                });
                ui.add_space(10.0);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_single_card(
        &mut self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        entry: &KeyEntry,
        filtered_keys: &[KeyEntry],
        groups: &[AccountGroup],
        sel_set: &HashSet<String>,
        shift_held: bool,
        mode: &str,
        mask_key: bool,
        mask_email: bool,
        mask_note: bool,
        mask_group: bool,
    ) {
        let palette = shared.palette;
        let is_active = self.data.active_key_id.as_deref() == Some(entry.id.as_str());
        let is_selected = sel_set.contains(&entry.id);
        let selecting = self.busy_select.contains(&entry.id);
        let syncing = self.busy_sync.contains(&entry.id);
        let precision = settings.usage_precision;

        let border = if is_active {
            Stroke::new(1.5, palette.success)
        } else if is_selected {
            Stroke::new(1.5, palette.primary)
        } else {
            Stroke::new(1.0, palette.border)
        };
        let fill = if is_selected {
            Color32::from_rgba_unmultiplied(
                palette.primary.r(),
                palette.primary.g(),
                palette.primary.b(),
                10,
            )
        } else {
            palette.bg_card
        };

        let key_text = display_key(&entry.key, mask_key);
        let email_text = entry
            .email
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|e| display_email(e, mask_email))
            .unwrap_or_else(|| "-".to_string());
        let note_text = {
            let n = display_note(entry.note.as_deref(), mask_note);
            if n.is_empty() {
                "-".to_string()
            } else {
                n
            }
        };
        let (st_label, st_color) = key_status_badge(entry);
        let tier = key_tier(entry);
        let (_, sub_color) = subscription_badge(&tier, entry.subscription.as_deref());
        let sub_text = entry
            .subscription
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("等级未知");
        let entry_gids = group_ids_of_key(entry);
        let entry_groups: Vec<String> = groups
            .iter()
            .filter(|g| entry_gids.contains(&g.id))
            .map(|g| {
                if mask_group {
                    "***".to_string()
                } else {
                    g.name.clone()
                }
            })
            .collect();
        let ratio = key_usage_ratio(entry);
        let pct_val = ratio * 100.0;
        let pct_str = if pct_val <= 0.0 {
            "0%".to_string()
        } else if pct_val >= 100.0 {
            "100%".to_string()
        } else {
            format!("{pct_val:.2}%")
        };
        let issue = key_issue_of(entry).map(str::to_string);
        let stats = self.stats.get(&entry.id).filter(|s| s.requests > 0).cloned();

        let frame_resp = Frame::new()
            .fill(fill)
            .stroke(border)
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if mode == "list" {
                    self.render_list_card_body(
                        ui,
                        shared,
                        settings,
                        entry,
                        &key_text,
                        &email_text,
                        &note_text,
                        st_label,
                        st_color,
                        sub_text,
                        sub_color,
                        &entry_groups,
                        ratio,
                        &pct_str,
                        issue.as_deref(),
                        is_active,
                        is_selected,
                        selecting,
                        syncing,
                        precision,
                        shift_held,
                        filtered_keys,
                    );
                } else {
                    // 头部：复选框 + Key / 邮箱 / 备注
                    ui.horizontal_top(|ui| {
                        let mut chk = is_selected;
                        if ui.checkbox(&mut chk, "").changed() {
                            self.toggle_select(&entry.id, shift_held, filtered_keys);
                        }
                        let id_resp = ui
                            .vertical(|ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(&key_text).monospace().strong().size(13.0));
                                ui.label(
                                    RichText::new(format!("邮箱：{email_text}"))
                                        .size(11.5)
                                        .color(palette.text_muted),
                                );
                                ui.label(
                                    RichText::new(format!("备注：{note_text}"))
                                        .size(11.5)
                                        .color(palette.text_muted),
                                );
                            })
                            .response
                            .interact(egui::Sense::click())
                            .on_hover_text("点击查看 API Key 详情");
                        if id_resp.clicked() {
                            self.detail_key_id = Some(entry.id.clone());
                            self.detail_show_secret = false;
                        }
                    });

                    ui.add_space(4.0);
                    // 标签行
                    ui.horizontal_wrapped(|ui| {
                        badge_pill(ui, st_label, st_color);
                        badge_pill(ui, sub_text, sub_color);
                        for gname in &entry_groups {
                            badge_pill(ui, gname, palette.primary);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let reg_txt = if entry.region.is_empty() {
                                DEFAULT_REGION
                            } else {
                                entry.region.as_str()
                            };
                            if ui
                                .small_button(format!("🌐 {reg_txt}"))
                                .on_hover_text(format!(
                                    "{}，点击修改所属区域",
                                    region_label(reg_txt)
                                ))
                                .clicked()
                            {
                                self.region_target_id = Some(entry.id.clone());
                                self.region_input = reg_txt.to_string();
                            }
                        });
                    });

                    ui.add_space(4.0);
                    // 用量块（点击看积分变化历史）
                    let usage_resp = Frame::new()
                        .fill(palette.bg_block)
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            if mode == "compact" {
                                ui.horizontal(|ui| {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(&pct_str)
                                                    .size(15.0)
                                                    .strong()
                                                    .color(usage_color(ratio)),
                                            );
                                            draw_segmented_bar(ui, palette, ratio, 12.0);
                                        },
                                    );
                                });
                            } else {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("使用量")
                                            .size(12.0)
                                            .color(palette.text_muted),
                                    );
                                    let upd = entry
                                        .last_checked_at
                                        .map(|ts| format_full_datetime(Some(ts)))
                                        .unwrap_or_else(|| "尚未同步".to_string());
                                    ui.label(
                                        RichText::new(upd).size(11.0).color(palette.text_muted),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(&pct_str)
                                                    .size(17.0)
                                                    .strong()
                                                    .color(usage_color(ratio)),
                                            );
                                        },
                                    );
                                });
                                ui.add_space(4.0);
                                draw_segmented_bar(ui, palette, ratio, 12.0);
                                ui.add_space(4.0);
                            }

                            ui.horizontal(|ui| {
                                let pair = format_credits_pair(
                                    Some(entry.used_credits.unwrap_or(0.0)),
                                    Some(entry.total_credits.unwrap_or(0.0)),
                                    precision,
                                    false,
                                );
                                ui.label(RichText::new(pair).size(12.0).strong());
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if let Some(reset_at) = entry.next_reset_at {
                                            let rem_days = key_days_remaining(entry).unwrap_or(0);
                                            ui.label(
                                                RichText::new(format!(
                                                    "📅 {} 重置",
                                                    format_date(Some(reset_at))
                                                ))
                                                .size(11.5)
                                                .color(palette.text_muted),
                                            )
                                            .on_hover_text(format!("额度重置剩余 {rem_days} 天"));
                                        } else {
                                            ui.label(
                                                RichText::new("已用 / 总额度")
                                                    .size(11.5)
                                                    .color(palette.text_muted),
                                            );
                                        }
                                    },
                                );
                            });
                        })
                        .response
                        .interact(egui::Sense::click())
                        .on_hover_text("点击查看积分变化");
                    if usage_resp.clicked() {
                        shared.push(UiAction::OpenKeyModal(KeyModalRequest::UsageHistory(
                            entry.id.clone(),
                        )));
                    }

                    // 卡片模式才展示 4 格网关调用统计
                    if mode != "compact" {
                        ui.add_space(4.0);
                        self.render_card_stat_grid(ui, palette, entry, stats.as_ref());
                    }

                    // 报错行
                    if let Some(ref err_msg) = issue {
                        ui.add_space(4.0);
                        let err_bg = Color32::from_rgba_unmultiplied(
                            palette.danger.r(),
                            palette.danger.g(),
                            palette.danger.b(),
                            20,
                        );
                        Frame::new()
                            .fill(err_bg)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(8, 3))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(err_msg)
                                            .size(11.5)
                                            .color(palette.danger),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(err_msg);
                            });
                    }

                    // 底部操作区
                    ui.add_space(4.0);
                    if mode != "compact" {
                        ui.separator();
                    }
                    self.render_card_actions(
                        ui,
                        shared,
                        settings,
                        entry,
                        is_active,
                        selecting,
                        syncing,
                    );
                }
            })
            .response;

        // 点击卡片空白区域切换勾选；右键弹出上下文菜单
        let click_resp = frame_resp.interact(egui::Sense::click());
        if click_resp.clicked() {
            self.toggle_select(&entry.id, shift_held, filtered_keys);
        }
        self.attach_card_context_menu(&frame_resp, shared, settings, entry);
    }

    fn render_card_stat_grid(
        &mut self,
        ui: &mut egui::Ui,
        palette: &ThemePalette,
        entry: &KeyEntry,
        stats: Option<&KeyGatewayUsageStats>,
    ) {
        let (req_str, rate_str, rate_col, rpm_str, credit_str, req_tip, credit_tip) = match stats {
            Some(s) => {
                let rate = s.succeeded as f64 / s.requests.max(1) as f64;
                let r_col = if rate >= 0.95 {
                    palette.success
                } else if rate >= 0.80 {
                    palette.warning
                } else {
                    palette.danger
                };
                let unit = s
                    .metered_unit
                    .as_deref()
                    .map(|u| format!(" {u}"))
                    .unwrap_or_default();
                let credit_val = if s.metered >= 10_000.0 {
                    compact_number(s.metered)
                } else {
                    format!("{:.2}", s.metered)
                };
                let mut r_tip = format!(
                    "对话请求 {} 次：成功 {} / 失败 {}",
                    s.requests, s.succeeded, s.failed
                );
                if s.aux_requests > 0 {
                    r_tip.push_str(&format!(
                        "\n另有辅助请求 {} 次（/mcp、模型列表等），失败 {} 次，不计入成功率",
                        s.aux_requests, s.aux_failed
                    ));
                }
                let c_tip = format!(
                    "经网关累计消耗 {:.4}{unit}（来自服务端计费事件）\n点击查看积分消耗曲线与明细",
                    s.metered
                );
                (
                    s.requests.to_string(),
                    format!("{:.2}%", rate * 100.0),
                    r_col,
                    s.rpm.to_string(),
                    credit_val,
                    r_tip,
                    c_tip,
                )
            }
            None => {
                let none = "该 Key 尚未经本地网关发出过请求".to_string();
                (
                    "-".to_string(),
                    "-".to_string(),
                    palette.text_primary,
                    "-".to_string(),
                    "-".to_string(),
                    none.clone(),
                    none,
                )
            }
        };

        let cells = [
            ("请求", req_str, palette.text_primary, req_tip, GatewayHistoryMetric::Requests),
            (
                "成功率",
                rate_str,
                rate_col,
                "2xx 响应占全部请求的比例，点击查看成功率曲线".to_string(),
                GatewayHistoryMetric::Requests,
            ),
            (
                "RPM",
                rpm_str,
                palette.text_primary,
                "最近一分钟经网关发出的请求数（重启后重新计算），点击查看请求量曲线".to_string(),
                GatewayHistoryMetric::Requests,
            ),
            (
                "积分",
                credit_str,
                palette.text_primary,
                credit_tip,
                GatewayHistoryMetric::Credits,
            ),
        ];

        ui.columns(4, |cols| {
            for (idx, (lbl, val, col, tip, metric)) in cells.into_iter().enumerate() {
                let resp = Frame::new()
                    .fill(palette.bg_block)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(4, 6))
                    .show(&mut cols[idx], |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new(lbl).size(11.0).color(palette.text_muted));
                            ui.label(RichText::new(&val).size(12.5).strong().color(col));
                        });
                    })
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_text(tip);
                if resp.clicked() {
                    self.gateway_history
                        .open_for(entry.id.clone(), metric, false);
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_card_actions(
        &mut self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        entry: &KeyEntry,
        is_active: bool,
        selecting: bool,
        syncing: bool,
    ) {
        let palette = shared.palette;
        ui.horizontal(|ui| {
            if is_active {
                ui.label(RichText::new("✓ 当前使用").size(12.0).strong().color(palette.success));
            } else if selecting {
                ui.spinner();
            } else if ui
                .add(egui::Button::new(RichText::new("⇄ 切换到该 Key").size(12.0).color(palette.primary)).frame(false))
                .clicked()
            {
                self.handle_select_key_click(entry.clone());
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button(RichText::new("🗑").color(palette.danger))
                    .on_hover_text("删除")
                    .clicked()
                {
                    self.request_remove_single(entry, settings);
                }
                if ui.small_button("✎").on_hover_text("修改备注").clicked() {
                    self.edit_note_id = Some(entry.id.clone());
                    self.edit_note_text = entry.note.clone().unwrap_or_default();
                }
                if ui
                    .small_button("🔌")
                    .on_hover_text("使用此 API Key 连接 Kiro CLI")
                    .clicked()
                {
                    self.kiro_cli.open_for(entry.id.clone(), false);
                }
                if ui
                    .small_button("📋")
                    .on_hover_text("复制完整 API Key")
                    .clicked()
                {
                    match copy_to_clipboard(&entry.key) {
                        Ok(()) => toast("success", "完整 API Key 已复制"),
                        Err(e) => toast("error", e),
                    }
                }
                if ui
                    .small_button("⚡")
                    .on_hover_text("测活（发一次真实对话）")
                    .clicked()
                {
                    shared.push(UiAction::OpenKeyModal(KeyModalRequest::Test(
                        entry.id.clone(),
                    )));
                }
                if syncing {
                    ui.spinner();
                } else if ui
                    .small_button("🔄")
                    .on_hover_text("刷新用量与积分")
                    .clicked()
                {
                    self.sync_single(&entry.id);
                }
            });
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_list_card_body(
        &mut self,
        ui: &mut egui::Ui,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        entry: &KeyEntry,
        key_text: &str,
        email_text: &str,
        note_text: &str,
        st_label: &str,
        st_color: Color32,
        sub_text: &str,
        sub_color: Color32,
        entry_groups: &[String],
        ratio: f64,
        pct_str: &str,
        issue: Option<&str>,
        is_active: bool,
        is_selected: bool,
        selecting: bool,
        syncing: bool,
        precision: bool,
        shift_held: bool,
        filtered_keys: &[KeyEntry],
    ) {
        let palette = shared.palette;
        ui.horizontal_wrapped(|ui| {
            let mut chk = is_selected;
            if ui.checkbox(&mut chk, "").changed() {
                self.toggle_select(&entry.id, shift_held, filtered_keys);
            }
            let id_resp = ui
                .vertical(|ui| {
                    ui.set_max_width(280.0);
                    ui.label(RichText::new(key_text).monospace().strong().size(12.5));
                    ui.label(
                        RichText::new(format!("邮箱：{email_text} · 备注：{note_text}"))
                            .size(11.5)
                            .color(palette.text_muted),
                    );
                })
                .response
                .interact(egui::Sense::click())
                .on_hover_text("点击查看详情");
            if id_resp.clicked() {
                self.detail_key_id = Some(entry.id.clone());
                self.detail_show_secret = false;
            }

            ui.add_space(6.0);
            badge_pill(ui, st_label, st_color);
            badge_pill(ui, sub_text, sub_color);
            for gname in entry_groups {
                badge_pill(ui, gname, palette.primary);
            }
            let reg_txt = if entry.region.is_empty() {
                DEFAULT_REGION
            } else {
                entry.region.as_str()
            };
            if ui.small_button(format!("🌐 {reg_txt}")).clicked() {
                self.region_target_id = Some(entry.id.clone());
                self.region_input = reg_txt.to_string();
            }

            ui.add_space(8.0);
            let usage_resp = Frame::new()
                .fill(palette.bg_block)
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.set_width(210.0);
                    ui.horizontal(|ui| {
                        draw_segmented_bar(ui, palette, ratio, 9.0);
                        ui.label(
                            RichText::new(pct_str)
                                .size(12.0)
                                .strong()
                                .color(usage_color(ratio)),
                        );
                    });
                    let pair = format_credits_pair(
                        Some(entry.used_credits.unwrap_or(0.0)),
                        Some(entry.total_credits.unwrap_or(0.0)),
                        precision,
                        false,
                    );
                    ui.label(RichText::new(pair).size(11.5));
                })
                .response
                .interact(egui::Sense::click())
                .on_hover_text("点击查看积分变化");
            if usage_resp.clicked() {
                shared.push(UiAction::OpenKeyModal(KeyModalRequest::UsageHistory(
                    entry.id.clone(),
                )));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.render_card_actions(
                    ui,
                    shared,
                    settings,
                    entry,
                    is_active,
                    selecting,
                    syncing,
                );
            });
        });

        if let Some(err_msg) = issue {
            ui.add_space(4.0);
            ui.label(RichText::new(err_msg).size(11.5).color(palette.danger))
                .on_hover_text(err_msg);
        }
    }

    fn attach_card_context_menu(
        &mut self,
        resp: &egui::Response,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        entry: &KeyEntry,
    ) {
        let sel_contains = self.selected_ids.iter().any(|s| s == &entry.id);
        let ids: Vec<String> = if sel_contains && self.selected_ids.len() > 1 {
            self.selected_ids.clone()
        } else {
            vec![entry.id.clone()]
        };
        let multi = ids.len() > 1;
        let cnt = ids.len();
        let in_trash = self.trash_view;
        let palette = shared.palette;

        resp.container_context_menu(|ui| {
            if in_trash {
                let restore_lbl = if multi {
                    format!("↩ 移出回收站（{cnt}个）")
                } else {
                    "↩ 移出回收站".to_string()
                };
                if ui.button(restore_lbl).clicked() {
                    self.move_to_trash(ids.clone(), false);
                    ui.close();
                }
                ui.separator();
                let del_lbl = if multi {
                    format!("🗑 彻底删除所选 API Key（{cnt}个）")
                } else {
                    "🗑 彻底删除".to_string()
                };
                if ui.button(RichText::new(del_lbl).color(palette.danger)).clicked() {
                    if multi {
                        self.request_remove_selected(settings);
                    } else {
                        self.request_remove_single(entry, settings);
                    }
                    ui.close();
                }
            } else {
                let note_lbl = if multi {
                    format!("✎ 设置备注（{cnt}个）")
                } else {
                    "✎ 设置备注".to_string()
                };
                if ui.button(note_lbl).clicked() {
                    if multi {
                        shared.push(UiAction::OpenKeyModal(KeyModalRequest::BatchNote(
                            ids.clone(),
                        )));
                    } else {
                        self.edit_note_id = Some(entry.id.clone());
                        self.edit_note_text = entry.note.clone().unwrap_or_default();
                    }
                    ui.close();
                }
                let grp_lbl = if multi {
                    format!("🗂 设置分组（{cnt}个）")
                } else {
                    "🗂 设置分组".to_string()
                };
                if ui.button(grp_lbl).clicked() {
                    shared.push(UiAction::OpenKeyModal(KeyModalRequest::GroupPicker(
                        ids.clone(),
                    )));
                    ui.close();
                }
                if ui.button("🌿 查询可用模型").clicked() {
                    self.open_models_modal(entry.id.clone());
                    ui.close();
                }
                ui.separator();
                let trash_lbl = if multi {
                    format!("🗑 放入回收站（{cnt}个）")
                } else {
                    "🗑 放入回收站".to_string()
                };
                if ui.button(trash_lbl).clicked() {
                    self.move_to_trash(ids.clone(), true);
                    ui.close();
                }
                let del_lbl = if multi {
                    format!("🗑 删除所选 API Key（{cnt}个）")
                } else {
                    "🗑 删除该 API Key".to_string()
                };
                if ui.button(RichText::new(del_lbl).color(palette.danger)).clicked() {
                    if multi {
                        self.request_remove_selected(settings);
                    } else {
                        self.request_remove_single(entry, settings);
                    }
                    ui.close();
                }
            }
        });
    }

    // ============ 详情侧边抽屉 ============

    fn render_detail_drawer(
        &mut self,
        ctx: &egui::Context,
        shared: &mut UiShared<'_>,
        settings: &AppSettings,
        mask_key: bool,
        mask_email: bool,
        mask_note: bool,
    ) {
        let Some(ref target_id) = self.detail_key_id.clone() else {
            return;
        };
        let Some(entry) = self.data.keys.iter().find(|k| k.id == *target_id).cloned() else {
            self.detail_key_id = None;
            return;
        };

        let palette = shared.palette;
        let precision = settings.usage_precision;
        let masked_note = display_note(entry.note.as_deref(), mask_note);
        let drawer_title = if masked_note.is_empty() {
            "API Key 详情".to_string()
        } else {
            masked_note.clone()
        };
        let is_current = self.data.active_key_id.as_deref() == Some(entry.id.as_str());
        let issue = key_issue_of(&entry).map(str::to_string);
        let syncing = self.busy_sync.contains(&entry.id);
        let selecting = self.busy_select.contains(&entry.id);

        let mut open = true;
        side_drawer(ctx, "key_detail_drawer", &drawer_title, 560.0, &mut open, |ui| {
            if let Some(ref err_msg) = issue {
                alert_box(ui, palette, palette.danger, err_msg, None);
                ui.add_space(8.0);
            }
            alert_box(
                ui,
                palette,
                palette.warning,
                "API Key 可直接调用 Kiro 官方服务，请勿分享给他人。",
                None,
            );
            ui.add_space(10.0);

            ui.horizontal(|ui| {
                ui.label(RichText::new("API Key").strong());
                if mask_key {
                    let lbl = if self.detail_show_secret {
                        "🙈 隐藏"
                    } else {
                        "👁 显示"
                    };
                    if ui.small_button(lbl).clicked() {
                        self.detail_show_secret = !self.detail_show_secret;
                    }
                }
            });
            section_card(ui, palette, |ui| {
                ui.set_width(ui.available_width());
                let shown_key = if !mask_key || self.detail_show_secret {
                    entry.key.clone()
                } else {
                    display_key(&entry.key, true)
                };
                ui.horizontal(|ui| {
                    ui.label(RichText::new("完整凭证").color(palette.text_muted));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("📋 复制").clicked() {
                            match copy_to_clipboard(&entry.key) {
                                Ok(()) => toast("success", "完整 API Key 已复制"),
                                Err(e) => toast("error", e),
                            }
                        }
                    });
                });
                ui.add(egui::Label::new(RichText::new(&shown_key).monospace().size(12.0)).selectable(true).wrap());
                ui.separator();

                ui.horizontal(|ui| {
                    ui.label(RichText::new("邮箱").color(palette.text_muted));
                    if let Some(ref em) = entry.email.as_deref().filter(|s| !s.is_empty()) {
                        ui.label(display_email(em, mask_email));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("📋 复制").clicked() {
                                match copy_to_clipboard(em) {
                                    Ok(()) => toast("success", "邮箱已复制"),
                                    Err(e) => toast("error", e),
                                }
                            }
                        });
                    } else {
                        ui.label(RichText::new("-").color(palette.text_muted));
                    }
                });
                ui.separator();

                ui.horizontal(|ui| {
                    ui.label(RichText::new("User ID").color(palette.text_muted));
                    if let Some(ref uid) = entry.user_id.as_deref().filter(|s| !s.is_empty()) {
                        ui.label(RichText::new(display_user_id(uid, mask_email)).monospace().size(12.0));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("📋 复制").clicked() {
                                match copy_to_clipboard(uid) {
                                    Ok(()) => toast("success", "User ID 已复制"),
                                    Err(e) => toast("error", e),
                                }
                            }
                        });
                    } else {
                        ui.label(RichText::new("-").color(palette.text_muted));
                    }
                });
            });

            ui.add_space(10.0);
            ui.label(RichText::new("基本信息").strong());
            section_card(ui, palette, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("状态").color(palette.text_muted));
                    let (st_lbl, st_col) = key_status_badge(&entry);
                    badge_pill(ui, st_lbl, st_col);
                    if is_current {
                        badge_pill(ui, "当前使用", palette.success);
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("备注").color(palette.text_muted));
                    ui.label(if masked_note.is_empty() { "-" } else { masked_note.as_str() });
                });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("区域").color(palette.text_muted));
                    ui.label(region_label(&entry.region));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("🌐 修改").clicked() {
                            self.region_target_id = Some(entry.id.clone());
                            self.region_input = entry.region.clone();
                        }
                    });
                });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("添加时间").color(palette.text_muted));
                    ui.label(format_full_datetime(Some(entry.created_at)));
                });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("最后同步").color(palette.text_muted));
                    ui.label(format_full_datetime(entry.last_checked_at));
                });
            });

            ui.add_space(10.0);
            ui.label(RichText::new("订阅").strong());
            section_card(ui, palette, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("套餐").color(palette.text_muted));
                    let tier = key_tier(&entry);
                    let (_, col) = subscription_badge(&tier, entry.subscription.as_deref());
                    badge_pill(
                        ui,
                        entry.subscription.as_deref().unwrap_or("未知"),
                        col,
                    );
                });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("下次重置").color(palette.text_muted));
                    let dt = format_date(entry.next_reset_at);
                    let extra = key_days_remaining(&entry)
                        .map(|d| format!("（{d} 天后）"))
                        .unwrap_or_default();
                    ui.label(format!("{dt}{extra}"));
                });
            });

            ui.add_space(10.0);
            ui.label(RichText::new("积分与用量").strong());
            section_card(ui, palette, |ui| {
                ui.set_width(ui.available_width());
                let ratio = key_usage_ratio(&entry);
                crate::ui::widgets::quota_bar(
                    ui,
                    palette,
                    entry.used_credits.unwrap_or(0.0),
                    entry.total_credits.unwrap_or(0.0),
                    10.0,
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "总计 {} Credits ({:.1}%)",
                        format_credits_pair(
                            entry.used_credits,
                            entry.total_credits,
                            precision,
                            false
                        ),
                        ratio * 100.0
                    ))
                    .size(12.0)
                    .color(palette.text_muted),
                );
                ui.separator();

                if let Some(base_tot) = entry.base_total_credits {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("基础额度").color(palette.text_muted));
                        ui.label(format_credits_pair(
                            entry.base_used_credits,
                            Some(base_tot),
                            precision,
                            false,
                        ));
                    });
                } else if entry.bonuses.as_ref().is_none_or(|b| b.is_empty()) {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("额度").color(palette.text_muted));
                        ui.label(format_credits_pair(
                            entry.used_credits,
                            entry.total_credits,
                            precision,
                            false,
                        ));
                    });
                }

                if let Some(ref bonuses) = entry.bonuses {
                    for b in bonuses {
                        ui.separator();
                        ui.horizontal(|ui| {
                            let name = if b.name.is_empty() {
                                "奖励额度"
                            } else {
                                b.name.as_str()
                            };
                            ui.label(RichText::new(name).color(palette.text_muted));
                            ui.vertical(|ui| {
                                let pair = format_credits_pair(
                                    Some(b.current),
                                    Some(b.limit),
                                    precision,
                                    false,
                                );
                                let exp = b
                                    .expires_at
                                    .as_deref()
                                    .map(|e| format!("（{e} 到期）"))
                                    .unwrap_or_default();
                                ui.label(format!("{pair}{exp}"));
                                let meta: Vec<&str> = [
                                    b.bonus_type.as_deref(),
                                    b.description.as_deref(),
                                ]
                                .into_iter()
                                .flatten()
                                .filter(|s| !s.is_empty())
                                .collect();
                                if !meta.is_empty() {
                                    ui.label(
                                        RichText::new(meta.join(" • "))
                                            .size(11.5)
                                            .color(palette.text_muted),
                                    );
                                }
                            });
                        });
                    }
                }
            });

            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                if is_current {
                    ui.add_enabled(false, egui::Button::new("✓ 当前使用"));
                } else if ui
                    .add_enabled(
                        !selecting,
                        primary_button(
                            if selecting {
                                "切换中…"
                            } else {
                                "⇄ 切换到该 Key"
                            },
                            palette,
                        ),
                    )
                    .clicked()
                {
                    self.handle_select_key_click(entry.clone());
                }

                if ui
                    .add_enabled(
                        !syncing,
                        egui::Button::new(if syncing { "刷新中…" } else { "🔄 刷新用量" }),
                    )
                    .clicked()
                {
                    self.sync_single(&entry.id);
                }
                if ui.button("⚡ 在线测活").clicked() {
                    shared.push(UiAction::OpenKeyModal(KeyModalRequest::Test(
                        entry.id.clone(),
                    )));
                }
                if ui.button("✎ 修改备注").clicked() {
                    self.edit_note_id = Some(entry.id.clone());
                    self.edit_note_text = entry.note.clone().unwrap_or_default();
                    self.detail_key_id = None;
                }
                if ui.button("📤 导出").clicked() {
                    let content = format!("{}\n", entry.key);
                    let fname = format!("kiro-api-key-{}.txt", entry.id);
                    let out = self.export_single_rx.clone();
                    spawn(async move {
                        let res = export_to_file(&content, &fname).await.map(|v| {
                            v.get("saved").and_then(|b| b.as_bool()).unwrap_or(false)
                        });
                        *out.lock().unwrap() = Some(res);
                        repaint();
                    });
                }
            });
        });

        if !open {
            self.detail_key_id = None;
        }
    }

    // ============ 视图内弹窗 ============

    fn render_edit_note_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let Some(ref kid) = self.edit_note_id.clone() else {
            return;
        };
        let mut open = true;
        modal_window(ctx, "key_edit_note_modal", "修改备注", 440.0, &mut open, |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut self.edit_note_text)
                    .desired_width(f32::INFINITY)
                    .desired_rows(3)
                    .hint_text("留空表示无备注"),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(primary_button("保存", palette)).clicked() {
                        match update_key(kid, &self.edit_note_text) {
                            Ok(data) => {
                                self.data = data;
                                self.data_arc = Some(get_key_data_arc());
                                self.edit_note_id = None;
                                toast("success", "备注已保存");
                            }
                            Err(e) => toast("error", e),
                        }
                    }
                    if ui.button("取消").clicked() {
                        self.edit_note_id = None;
                    }
                });
            });
        });
        if !open {
            self.edit_note_id = None;
        }
    }

    fn render_region_modal(
        &mut self,
        ctx: &egui::Context,
        palette: &ThemePalette,
        mask_key: bool,
    ) {
        let Some(ref kid) = self.region_target_id.clone() else {
            return;
        };
        let Some(entry) = self.data.keys.iter().find(|k| k.id == *kid).cloned() else {
            self.region_target_id = None;
            return;
        };
        let mut open = true;
        modal_window(ctx, "key_region_modal", "修改所属区域", 480.0, &mut open, |ui| {
            ui.label(RichText::new("API Key").strong());
            ui.label(RichText::new(display_key(&entry.key, mask_key)).monospace());
            ui.add_space(8.0);
            ui.label(RichText::new("区域 *").strong());
            ui.add_enabled_ui(!self.saving_region, |ui| {
                region_selector_ui(ui, "key_change_region", &mut self.region_input);
            });
            ui.add_space(8.0);
            alert_box(
                ui,
                palette,
                palette.warning,
                "换区后该 Key 已缓存的订阅、额度与积分历史会被清空，需要重新同步。",
                None,
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(!self.saving_region, primary_button("保存", palette))
                        .clicked()
                    {
                        let next = self.region_input.trim().to_string();
                        if next.is_empty() {
                            toast("warn", "请选择或填写区域");
                        } else if next == entry.region {
                            self.region_target_id = None;
                        } else {
                            self.saving_region = true;
                            let id = entry.id.clone();
                            let out = self.region_rx.clone();
                            spawn(async move {
                                let res = update_key_region(&id, &next).await;
                                *out.lock().unwrap() = Some((id, res));
                                repaint();
                            });
                        }
                    }
                    if ui
                        .add_enabled(!self.saving_region, egui::Button::new("取消"))
                        .clicked()
                    {
                        self.region_target_id = None;
                    }
                    if self.saving_region {
                        ui.spinner();
                    }
                });
            });
        });
        if !open && !self.saving_region {
            self.region_target_id = None;
        }
    }

    fn render_models_modal(
        &mut self,
        ctx: &egui::Context,
        palette: &ThemePalette,
        mask_key: bool,
    ) {
        let Some(ref kid) = self.models_target_id.clone() else {
            return;
        };
        let subject = self
            .data
            .keys
            .iter()
            .find(|k| k.id == *kid)
            .map(|k| display_key(&k.key, mask_key))
            .unwrap_or_else(|| kid.clone());

        let mut open = true;
        modal_window(ctx, "key_models_modal", "可用模型", 920.0, &mut open, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("可用模型").strong());
                ui.label(RichText::new(&subject).monospace().color(palette.text_muted));
                if !self.models_loading && self.models_error.is_empty() {
                    badge_pill(
                        ui,
                        &format!("{} 个", self.models_list.len()),
                        palette.info,
                    );
                }
            });
            ui.add_space(8.0);

            if self.models_loading {
                ui.vertical_centered(|ui| {
                    ui.add_space(40.0);
                    ui.spinner();
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("正在向 Kiro 官方查询可用模型…")
                            .color(palette.text_muted),
                    );
                    ui.add_space(40.0);
                });
            } else if !self.models_error.is_empty() {
                alert_box(ui, palette, palette.danger, "查询失败", Some(&self.models_error));
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("key_models_grid_scroll")
                    .max_height(460.0)
                    .show(ui, |ui| {
                        let cols = ((ui.available_width() / 220.0).floor() as usize).clamp(1, 4);
                        for chunk in self.models_list.chunks(cols) {
                            ui.columns(cols, |columns| {
                                for (idx, m) in chunk.iter().enumerate() {
                                    section_card(&mut columns[idx], palette, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.vertical(|ui| {
                                                let name = m
                                                    .model_name
                                                    .as_deref()
                                                    .unwrap_or(&m.model_id);
                                                ui.label(RichText::new(name).strong().size(13.0));
                                                ui.label(
                                                    RichText::new(&m.model_id)
                                                        .monospace()
                                                        .size(11.0)
                                                        .color(palette.text_muted),
                                                );
                                            });
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::TOP),
                                                |ui| {
                                                    let rate_txt = format_rate(m.rate);
                                                    let col = match m.rate {
                                                        Some(r) if r < 1.0 => palette.success,
                                                        Some(r) if r < 2.0 => palette.primary,
                                                        Some(_) => palette.warning,
                                                        None => palette.text_muted,
                                                    };
                                                    badge_pill(
                                                        ui,
                                                        if rate_txt.is_empty() {
                                                            "—"
                                                        } else {
                                                            &rate_txt
                                                        },
                                                        col,
                                                    );
                                                },
                                            );
                                        });
                                        if let Some(ref desc) = m.description {
                                            if !desc.is_empty() {
                                                ui.add_space(2.0);
                                                ui.label(
                                                    RichText::new(desc)
                                                        .size(11.0)
                                                        .color(palette.text_muted),
                                                );
                                            }
                                        }
                                        ui.separator();
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "输入 {}  ·  输出 {}",
                                                    fmt_tokens(m.max_input_tokens),
                                                    fmt_tokens(m.max_output_tokens)
                                                ))
                                                .size(11.5)
                                                .color(palette.text_muted),
                                            );
                                        });
                                        if let Some(ref eff) = m.effort {
                                            let opts: Vec<String> = eff
                                                .options
                                                .iter()
                                                .map(|o| {
                                                    if eff.default.as_deref() == Some(o.as_str()) {
                                                        format!("{o} (默认)")
                                                    } else {
                                                        o.clone()
                                                    }
                                                })
                                                .collect();
                                            ui.label(
                                                RichText::new(format!("档位：{}", opts.join(" / ")))
                                                    .size(11.0)
                                                    .color(palette.primary),
                                            );
                                        } else {
                                            ui.label(
                                                RichText::new("推理档位：不支持")
                                                    .size(11.0)
                                                    .color(palette.text_muted),
                                            );
                                        }
                                    });
                                }
                            });
                            ui.add_space(8.0);
                        }
                    });
            }

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            !self.models_loading,
                            primary_button("🔄 重新获取", palette),
                        )
                        .clicked()
                    {
                        self.open_models_modal(kid.clone());
                    }
                    if ui.button("关闭").clicked() {
                        self.models_target_id = None;
                    }
                });
            });
        });
        if !open {
            self.models_target_id = None;
        }
    }

    fn render_batch_query_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        if !self.batch_query_open {
            return;
        }
        let mut open = self.batch_query_open;
        let (parsed, overflow) = parse_batch_query_lines(&self.batch_query_text);
        modal_window(ctx, "key_batch_query_modal", "批量查询", 540.0, &mut open, |ui| {
            ui.label(
                RichText::new(format!(
                    "一行一个关键字，在 API Key、邮箱、备注里模糊匹配（包含即可、不区分大小写），命中任意一行即显示。一次最多 {BATCH_QUERY_LIMIT} 个。"
                ))
                .size(12.0)
                .color(palette.text_muted),
            );
            ui.add_space(8.0);
            egui::ScrollArea::vertical()
                .id_salt("key_batch_query_scroll")
                .max_height(220.0)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut self.batch_query_text)
                            .desired_width(f32::INFINITY)
                            .desired_rows(10)
                            .font(egui::TextStyle::Monospace)
                            .hint_text("ksk_xxxxxxxx\na@gmail.com\n备注里的关键字"),
                    );
                });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(format!(
                    "已识别 {} 个关键字（空行已忽略、重复已合并）",
                    parsed.len()
                ));
                if overflow > 0 {
                    ui.label(
                        RichText::new(format!("超出上限 {overflow} 个"))
                            .color(palette.warning),
                    );
                }
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("📋 粘贴").clicked() {
                    match arboard::Clipboard::new().and_then(|mut cb| cb.get_text()) {
                        Ok(clip) => {
                            let trimmed = clip.trim();
                            if trimmed.is_empty() {
                                toast("info", "剪贴板是空的");
                            } else if self.batch_query_text.trim().is_empty() {
                                self.batch_query_text = trimmed.to_string();
                            } else {
                                self.batch_query_text = format!(
                                    "{}\n{}",
                                    self.batch_query_text.trim_end(),
                                    trimmed
                                );
                            }
                        }
                        Err(e) => toast("error", format!("读取剪贴板失败：{e}")),
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let submit_lbl = if parsed.is_empty() {
                        "查询".to_string()
                    } else {
                        format!("查询 {} 个", parsed.len())
                    };
                    if ui.add(primary_button(submit_lbl, palette)).clicked() {
                        if overflow > 0 {
                            toast(
                                "warn",
                                format!("超出 {BATCH_QUERY_LIMIT} 个上限，后面的 {overflow} 个未参与查询"),
                            );
                        }
                        self.batch_query = parsed.clone();
                        self.batch_query_open = false;
                        if !self.batch_query.is_empty() {
                            let (_, _, _, _, hits, missing) = self.compute_lists();
                            let msg = if missing.is_empty() {
                                format!(
                                    "批量查询 {} 个关键字：{} 个有结果",
                                    self.batch_query.len(),
                                    hits
                                )
                            } else {
                                format!(
                                    "批量查询 {} 个关键字：{} 个有结果，{} 个未找到",
                                    self.batch_query.len(),
                                    hits,
                                    missing.len()
                                )
                            };
                            toast(if missing.is_empty() { "success" } else { "warn" }, msg);
                        }
                    }
                    if ui.button("取消").clicked() {
                        self.batch_query_open = false;
                    }
                });
            });
        });
        self.batch_query_open = open && self.batch_query_open;
    }

    fn render_delete_confirm_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let Some(ref dc) = self.delete_confirm.clone() else {
            return;
        };
        let mut open = true;
        modal_window(ctx, "key_delete_confirm_modal", &dc.title, 440.0, &mut open, |ui| {
            ui.label(&dc.content);
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("彻底删除").color(Color32::WHITE))
                                .fill(palette.danger),
                        )
                        .clicked()
                    {
                        let ids = dc.ids.clone();
                        self.delete_confirm = None;
                        self.execute_delete_ids(&ids);
                    }
                    if !dc.in_trash && ui.button("放入回收站").clicked() {
                        let ids = dc.ids.clone();
                        self.delete_confirm = None;
                        self.move_to_trash(ids, true);
                    }
                    if ui.button("取消").clicked() {
                        self.delete_confirm = None;
                    }
                });
            });
        });
        if !open {
            self.delete_confirm = None;
        }
    }

    fn render_config_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        if !self.config_open {
            return;
        }
        let mut open = self.config_open;
        modal_window(ctx, "key_gateway_config_modal", "网关配置", 440.0, &mut open, |ui| {
            ui.columns(2, |cols| {
                cols[0].label(RichText::new("KRS 生成面端口 *").strong());
                cols[0].add_enabled(
                    !self.saving_config,
                    egui::DragValue::new(&mut self.config_krs)
                        .range(1024..=65535)
                        .speed(1),
                );
                cols[1].label(RichText::new("CPS 控制面端口 *").strong());
                cols[1].add_enabled(
                    !self.saving_config,
                    egui::DragValue::new(&mut self.config_cps)
                        .range(1024..=65535)
                        .speed(1),
                );
            });
            ui.add_space(10.0);
            alert_box(
                ui,
                palette,
                palette.info,
                "建议保持默认端口；端口需为 1024–65535 的整数，且 KRS 与 CPS 不能相同。",
                None,
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(!self.saving_config, primary_button("保存", palette))
                        .clicked()
                    {
                        let ports = GatewayPorts {
                            krs: self.config_krs,
                            cps: self.config_cps,
                        };
                        self.saving_config = true;
                        let out = self.config_rx.clone();
                        spawn(async move {
                            let res = configure_gateway(Some(ports)).await;
                            *out.lock().unwrap() = Some(res);
                            repaint();
                        });
                    }
                    if ui
                        .add_enabled(!self.saving_config, egui::Button::new("取消"))
                        .clicked()
                    {
                        self.config_open = false;
                    }
                    if self.saving_config {
                        ui.spinner();
                    }
                });
            });
        });
        if !self.saving_config {
            self.config_open = open && self.config_open;
        }
    }

    fn render_gateway_confirm_modal(
        &mut self,
        ctx: &egui::Context,
        palette: &ThemePalette,
        mask_key: bool,
        mask_note: bool,
    ) {
        let Some(ref gc) = self.gateway_confirm.clone() else {
            return;
        };
        let (title, body, ok_text, is_danger) = match gc {
            GatewayConfirm::Select(entry) => (
                "API Key 网关未开启",
                format!(
                    "切换到 {} 前需要先开启网关。开启后会将 Kiro IDE 的 AI 请求端点切换到本地网关。",
                    key_confirm_label(entry, mask_key, mask_note)
                ),
                "开启网关并使用该 API Key",
                false,
            ),
            GatewayConfirm::Toggle { enabling, entry } => {
                if *enabling {
                    let lbl = entry
                        .as_ref()
                        .map(|e| key_confirm_label(e, mask_key, mask_note))
                        .unwrap_or_default();
                    (
                        "开启 API Key 网关",
                        format!(
                            "开启后会将 Kiro IDE 的 AI 请求端点切换到本地网关，并使用列表最上方的第一个 API Key：{lbl}"
                        ),
                        "开启网关",
                        false,
                    )
                } else {
                    (
                        "关闭 API Key 网关",
                        "关闭后会停止接管 Kiro IDE 的 AI 请求，并还原官方端点。".to_string(),
                        "关闭网关",
                        true,
                    )
                }
            }
            GatewayConfirm::SwitchKey(entry) => (
                "切换 API Key",
                format!(
                    "确定将接管 Key 切换为 {}？后续网关请求会立即使用该 Key。",
                    key_confirm_label(entry, mask_key, mask_note)
                ),
                "确认切换",
                false,
            ),
        };

        let busy = self.toggling_gateway || !self.busy_select.is_empty();
        let mut open = true;
        modal_window(ctx, "key_gateway_confirm_modal", title, 460.0, &mut open, |ui| {
            ui.add(egui::Label::new(body).wrap());
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ok_btn = if is_danger {
                        egui::Button::new(RichText::new(ok_text).color(Color32::WHITE))
                            .fill(palette.danger)
                    } else {
                        primary_button(ok_text, palette)
                    };
                    if ui.add_enabled(!busy, ok_btn).clicked() {
                        match gc {
                            GatewayConfirm::Select(entry) => {
                                self.run_enable_gateway(Some(entry.id.clone()), false);
                            }
                            GatewayConfirm::Toggle { enabling, entry } => {
                                if *enabling {
                                    self.run_enable_gateway(
                                        entry.as_ref().map(|e| e.id.clone()),
                                        false,
                                    );
                                } else {
                                    self.run_disable_gateway();
                                }
                            }
                            GatewayConfirm::SwitchKey(entry) => {
                                self.run_select_key(entry.id.clone());
                            }
                        }
                    }
                    if ui.add_enabled(!busy, egui::Button::new("取消")).clicked() {
                        self.gateway_confirm = None;
                    }
                    if busy {
                        ui.spinner();
                    }
                });
            });
        });
        if !open && !busy {
            self.gateway_confirm = None;
        }
    }

    fn render_conflict_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let Some((ref conflict, ref key_id)) = self.conflict_prompt.clone() else {
            return;
        };
        let mut open = true;
        modal_window(
            ctx,
            "key_gateway_conflict_modal",
            "Kiro IDE 已被其它本地网关接管",
            540.0,
            &mut open,
            |ui| {
                ui.label("Kiro IDE 的 AI 请求端点当前指向下面的本地地址，说明有其它网关或同类工具正在接管：");
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    for ep in &conflict.endpoints {
                        badge_pill(ui, ep, palette.warning);
                    }
                });
                ui.add_space(8.0);
                alert_box(
                    ui,
                    palette,
                    palette.warning,
                    "强制接管会结束占用这些端口的本地进程，并把端点改写到本应用网关。",
                    Some("其它工具的接管会立即失效；若它以 Kiro IDE 扩展形式运行，扩展进程会一起结束，建议随后重启 IDE。"),
                );
                ui.add_space(6.0);
                let ports_txt = if conflict.ports.is_empty() {
                    "未识别".to_string()
                } else {
                    conflict
                        .ports
                        .iter()
                        .map(|p| p.to_string())
                        .collect::<Vec<_>>()
                        .join("、")
                };
                ui.label(
                    RichText::new(format!(
                        "冲突端口：{ports_txt} · 本应用网关端口：KRS {} / CPS {}",
                        self.data.ports.krs, self.data.ports.cps
                    ))
                    .size(12.0)
                    .color(palette.text_muted),
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !self.forcing_takeover,
                                egui::Button::new(
                                    RichText::new("⏻ 强制关闭并接管").color(Color32::WHITE),
                                )
                                .fill(palette.danger),
                            )
                            .clicked()
                        {
                            self.run_enable_gateway(key_id.clone(), true);
                        }
                        if ui
                            .add_enabled(!self.forcing_takeover, egui::Button::new("取消"))
                            .clicked()
                        {
                            self.conflict_prompt = None;
                        }
                        if self.forcing_takeover {
                            ui.spinner();
                        }
                    });
                });
            },
        );
        if !open && !self.forcing_takeover {
            self.conflict_prompt = None;
        }
    }

    fn render_restart_modal(
        &mut self,
        ctx: &egui::Context,
        palette: &ThemePalette,
        mask_key: bool,
        mask_note: bool,
    ) {
        let Some(ref rp) = self.restart_prompt.clone() else {
            return;
        };
        let title = match rp.reason {
            RestartPromptReason::GatewayEnabled => "API Key 接管已开启",
            RestartPromptReason::GatewayDisabled => "API Key 接管已关闭",
            RestartPromptReason::KeySelected => "当前 API Key 已切换",
        };
        let key_label = rp.key_id.as_deref().and_then(|id| {
            self.data
                .keys
                .iter()
                .find(|k| k.id == id)
                .map(|e| key_confirm_label(e, mask_key, mask_note))
        });

        let lead = match rp.reason {
            RestartPromptReason::KeySelected => "当前凭证切换已完成。",
            RestartPromptReason::GatewayDisabled => "Kiro IDE 的 AI 请求端点已恢复为官方服务。",
            RestartPromptReason::GatewayEnabled => "Kiro IDE 的 AI 请求端点已配置为本地 API Key 网关。",
        };

        let msg = match rp.reason {
            RestartPromptReason::KeySelected => format!(
                "已切换为 {}，后续网关请求会立即使用该 Key。",
                key_label.as_deref().unwrap_or("新的 API Key")
            ),
            RestartPromptReason::GatewayDisabled => {
                if rp.need_restart {
                    "API Key 网关已关闭。Kiro IDE 需要重启后，才会重新加载恢复后的官方端点。"
                        .to_string()
                } else {
                    "API Key 网关已关闭，Kiro IDE 的官方端点已经恢复。".to_string()
                }
            }
            RestartPromptReason::GatewayEnabled => {
                let enabled_txt = match key_label {
                    Some(ref kl) => format!("已开启网关并将 {kl} 设为当前 API Key。"),
                    None => "API Key 网关已开启。".to_string(),
                };
                if rp.need_restart {
                    format!("{enabled_txt} Kiro IDE 需要重启后，才会重新加载本地网关端点。")
                } else {
                    format!("{enabled_txt} 如当前 IDE 会话未重新连接，可重启后继续使用。")
                }
            }
        };

        let tip = if rp.reason == RestartPromptReason::KeySelected {
            "网关会实时读取当前 Key；重启可让 IDE 当前会话重新建立连接。"
        } else {
            "已经运行的 Kiro IDE 可能仍缓存旧端点，建议现在重启以确保配置完全生效。"
        };

        let mut open = true;
        modal_window(ctx, "key_restart_ide_modal", title, 500.0, &mut open, |ui| {
            ui.label(lead);
            ui.add_space(6.0);
            alert_box(
                ui,
                palette,
                if rp.need_restart {
                    palette.warning
                } else {
                    palette.success
                },
                &msg,
                None,
            );
            ui.add_space(6.0);
            ui.label(RichText::new(tip).size(12.0).color(palette.text_muted));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            !self.restarting_ide,
                            primary_button("🔄 立即重启 Kiro IDE", palette),
                        )
                        .clicked()
                    {
                        self.restarting_ide = true;
                        let out = self.restart_rx.clone();
                        spawn(async move {
                            let res = restart_kiro_ide().await;
                            *out.lock().unwrap() = Some(res);
                            repaint();
                        });
                    }
                    if ui
                        .add_enabled(!self.restarting_ide, egui::Button::new("稍后手动重启"))
                        .clicked()
                    {
                        self.restart_prompt = None;
                    }
                    if self.restarting_ide {
                        ui.spinner();
                    }
                });
            });
        });
        if !open && !self.restarting_ide {
            self.restart_prompt = None;
        }
    }

    fn render_unsupported_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        if !self.unsupported_modal_open {
            return;
        }
        let ver = self
            .capability
            .as_ref()
            .and_then(|c| c.version.as_deref())
            .unwrap_or("(未知版本)");
        let mut open = self.unsupported_modal_open;
        modal_window(
            ctx,
            "key_gateway_unsupported_modal",
            "当前 Kiro 版本不支持本地网关",
            440.0,
            &mut open,
            |ui| {
                ui.label(format!("检测到 Kiro {ver}，当前版本不支持本地网关。"));
                ui.label("请升级 Kiro 到 0.12.xxx 及以上版本后再使用。");
                ui.add_space(6.0);
                if ui.link("前往 Kiro 官网下载最新版本 →").clicked() {
                    let _ = open::that(KIRO_DOWNLOAD_URL);
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(primary_button("我知道了", palette)).clicked() {
                            self.unsupported_modal_open = false;
                        }
                    });
                });
            },
        );
        self.unsupported_modal_open = open && self.unsupported_modal_open;
    }
}

fn fmt_tokens(n: Option<u64>) -> String {
    match n {
        None | Some(0) => "-".to_string(),
        Some(v) if v >= 1_000_000 => format!("{:.2}M", v as f64 / 1_000_000.0)
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
            + "M",
        Some(v) if v >= 1000 => {
            let s = format!("{:.1}", v as f64 / 1000.0);
            format!("{}K", s.trim_end_matches('0').trim_end_matches('.'))
        }
        Some(v) => v.to_string(),
    }
}
