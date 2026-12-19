// 账号后台批处理与定时调度器：从前端 Pinia stores/accounts.ts 迁移到 Rust 后台异步任务，
// 确保隐藏到托盘 / 关窗后仍准时按计划运行，并受全局频率限制、通道并发锁与冷却窗口保护。
use crate::accounts::refresh_log::{get_refresh_task_logs, upsert_refresh_task_log};
use crate::accounts::usage_history::append_usage_point;
use crate::accounts::{check_account_status, refresh_account_token};
use crate::events::{emit, AppEvent};
use crate::logging::log;
use crate::runtime::spawn;
use crate::store::aux::{read_aux_field, set_aux_field};
use crate::store::{get_account_data, get_account_data_arc, get_settings, set_account_data};
use crate::types::{
    is_account_trashed, is_credential_rejected, is_key_trashed, Account, KeyEntry,
    RefreshStepCount, RefreshStepResult, RefreshTaskItem, RefreshTaskLog,
};
use crate::utils::now_ms;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::Semaphore;
use uuid::Uuid;

const SCHEDULER_STORE: &str = "kiro-scheduler-state";
const KEY_LAST_RUN_FIELD: &str = "accountKeyLastRun";
const USAGE_LAST_RUN_FIELD: &str = "accountUsageLastRun";
const AUTO_REFRESH_WINDOW_MS: i64 = 15 * 60 * 1000;
const STAGGER_MS: u64 = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BatchKind {
    Refresh,
    Check,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountLane {
    Key,
    Usage,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaneTaskState {
    pub running: bool,
    pub task_type: String,
    pub label: String,
    pub total: usize,
    pub done: usize,
    pub aborting: bool,
    pub throttle_until: Option<i64>,
    pub log_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSchedulerSnapshot {
    pub key_task: LaneTaskState,
    pub usage_task: LaneTaskState,
    pub next_key_refresh_at: Option<i64>,
    pub next_usage_refresh_at: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct BatchResult {
    pub success: usize,
    pub failed: usize,
    pub skipped: usize,
    pub aborted: bool,
    pub messages: Vec<String>,
}

#[derive(Default)]
struct LaneControl {
    state: LaneTaskState,
    aborted: bool,
    run_id: u64,
}

struct SchedulerRuntime {
    key: LaneControl,
    usage: LaneControl,
    next_key_refresh_at: Option<i64>,
    next_usage_refresh_at: Option<i64>,
    applied_key_interval: i64,
    applied_usage_interval: i64,
    auto_key_running: bool,
    auto_usage_running: bool,
    in_flight_ids: HashSet<String>,
    loop_started: bool,
}

impl Default for SchedulerRuntime {
    fn default() -> Self {
        Self {
            key: LaneControl::default(),
            usage: LaneControl::default(),
            next_key_refresh_at: None,
            next_usage_refresh_at: None,
            applied_key_interval: 0,
            applied_usage_interval: 0,
            auto_key_running: false,
            auto_usage_running: false,
            in_flight_ids: HashSet::new(),
            loop_started: false,
        }
    }
}

static STATE: OnceLock<Mutex<SchedulerRuntime>> = OnceLock::new();
static NEXT_RUN_SEQ: AtomicU64 = AtomicU64::new(1);
static KEY_OP_NOTIFY: OnceLock<tokio::sync::Notify> = OnceLock::new();
static USAGE_OP_NOTIFY: OnceLock<tokio::sync::Notify> = OnceLock::new();

fn state() -> &'static Mutex<SchedulerRuntime> {
    STATE.get_or_init(|| Mutex::new(SchedulerRuntime::default()))
}

fn lane_notify(lane: AccountLane) -> &'static tokio::sync::Notify {
    match lane {
        AccountLane::Key => KEY_OP_NOTIFY.get_or_init(tokio::sync::Notify::new),
        AccountLane::Usage => USAGE_OP_NOTIFY.get_or_init(tokio::sync::Notify::new),
    }
}

fn read_last_run(field: &str) -> i64 {
    read_aux_field::<i64>(SCHEDULER_STORE, field).unwrap_or(0).max(0)
}

fn mark_last_run(field: &str) {
    set_aux_field(SCHEDULER_STORE, field, &now_ms());
}

fn emit_tick() {
    emit(AppEvent::SchedulerTick);
}

pub fn scheduler_snapshot() -> AccountSchedulerSnapshot {
    let g = state().lock().unwrap();
    AccountSchedulerSnapshot {
        key_task: g.key.state.clone(),
        usage_task: g.usage.state.clone(),
        next_key_refresh_at: g.next_key_refresh_at,
        next_usage_refresh_at: g.next_usage_refresh_at,
    }
}

pub fn any_task_running() -> bool {
    let g = state().lock().unwrap();
    g.key.state.running || g.usage.state.running
}

pub fn cancel_task(lane: AccountLane) {
    let changed = {
        let mut g = state().lock().unwrap();
        let ctrl = match lane {
            AccountLane::Key => &mut g.key,
            AccountLane::Usage => &mut g.usage,
        };
        if ctrl.state.running {
            ctrl.aborted = true;
            ctrl.state.aborting = true;
            true
        } else {
            false
        }
    };
    if changed {
        emit_tick();
    }
}

pub fn cancel_all_tasks() {
    let changed = {
        let mut g = state().lock().unwrap();
        let mut c = false;
        if g.key.state.running {
            g.key.aborted = true;
            g.key.state.aborting = true;
            c = true;
        }
        if g.usage.state.running {
            g.usage.aborted = true;
            g.usage.state.aborting = true;
            c = true;
        }
        c
    };
    if changed {
        emit_tick();
    }
}

/// 全量 / 自动刷新用量时跳过的原因：invalid 封禁或凭证失效，exhausted 额度已用完
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageSkipReason {
    Invalid,
    Exhausted,
}

/// 账号刷新计划：分别决定密钥步骤和积分步骤是否执行
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountRefreshPlan {
    pub key: bool,
    pub usage: bool,
    pub reason: Option<UsageSkipReason>,
}

/// 批量刷新跳过凭据拒绝、权限不足和账号封禁，限流与服务端故障仍可重试
pub fn is_permanent_failure(message: &str) -> bool {
    let m = message.to_lowercase();
    if m.is_empty() {
        return false;
    }
    // 限流与服务端故障优先判定为临时故障
    if m.contains("429") || m.contains("too many requests") {
        return false;
    }
    let has_5xx = m.as_bytes().windows(3).enumerate().any(|(i, w)| {
        w[0] == b'5'
            && w[1].is_ascii_digit()
            && w[2].is_ascii_digit()
            && (i == 0 || !m.as_bytes()[i - 1].is_ascii_alphanumeric())
            && (i + 3 == m.len() || !m.as_bytes()[i + 3].is_ascii_alphanumeric())
    });
    if has_5xx || m.contains("timeout") || m.contains("fetch failed") {
        return false;
    }
    if is_credential_rejected(&m) {
        return true;
    }
    if m.contains("accountsuspended")
        || m.contains("suspended")
        || m.contains("banned")
        || message.contains("封禁")
    {
        return true;
    }
    m.contains("403") || m.contains("forbidden")
}

/// 还没到额度重置时间（没有重置时间也算没到）
pub fn before_reset(reset_at: Option<i64>, now: i64) -> bool {
    !reset_at.is_some_and(|r| r > 0 && now >= r)
}

fn parse_reset_date_ms(raw: Option<&str>) -> Option<i64> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp_millis());
    }
    if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f") {
        return Some(dt.and_utc().timestamp_millis());
    }
    if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
        return Some(dt.and_utc().timestamp_millis());
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return d.and_hms_opt(0, 0, 0).map(|dt| dt.and_utc().timestamp_millis());
    }
    None
}

/// 账号额度已用完且还没到重置时间；开启了超额付费（overageEnabled）的账号不算用完
pub fn is_account_usage_exhausted(account: &Account, now: i64) -> bool {
    let usage = &account.usage;
    if !(usage.limit > 0.0) || usage.current < usage.limit {
        return false;
    }
    if usage
        .resource_detail
        .as_ref()
        .and_then(|d| d.overage_enabled)
        == Some(true)
    {
        return false;
    }
    let reset_at = parse_reset_date_ms(usage.next_reset_date.as_deref())
        .or(account.subscription.expires_at);
    before_reset(reset_at, now)
}

/// API Key 额度已用完且还没到重置时间
pub fn is_key_usage_exhausted(entry: &KeyEntry, now: i64) -> bool {
    let total = entry.total_credits.unwrap_or(0.0);
    if !(total > 0.0) || entry.used_credits.unwrap_or(0.0) < total {
        return false;
    }
    before_reset(entry.next_reset_at, now)
}

/// IDE 当前账号必须保持密钥刷新，避免影响正在使用的会话
pub fn skips_exhausted_key(account: &Account, skip_key: bool, now: i64) -> bool {
    skip_key && !account.is_active && is_account_usage_exhausted(account, now)
}

/// API Key 的异常原因：管理面同步错误与对话测活错误取并集
pub fn key_issue_of(entry: &KeyEntry) -> Option<&str> {
    entry
        .last_error
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| entry.last_chat_error.as_deref().filter(|s| !s.is_empty()))
}

/// 判断是否应跳过账号用量刷新（与 frontend `shouldSkipAccountUsageRefresh` 保持一致）
pub fn should_skip_usage_refresh(acc: &Account) -> bool {
    if is_account_trashed(acc) || acc.status == "banned" || acc.status == "expired" {
        return true;
    }
    if acc.status == "error" {
        if let Some(ref err) = acc.last_error {
            if is_permanent_failure(err) {
                return true;
            }
        }
    }
    false
}

/// 全量与自动刷新按可用性和额度策略筛选密钥、积分步骤。凭证失效或封禁时跳过整个账号
pub fn account_refresh_plan(
    account: &Account,
    want_key: bool,
    want_usage: bool,
    skip_key: bool,
    skip_usage: bool,
    now: i64,
) -> AccountRefreshPlan {
    if should_skip_usage_refresh(account) {
        return AccountRefreshPlan {
            key: false,
            usage: false,
            reason: Some(UsageSkipReason::Invalid),
        };
    }
    let key = want_key && !skips_exhausted_key(account, skip_key, now);
    let usage = want_usage && !(skip_usage && is_account_usage_exhausted(account, now));
    let dropped = (want_key && !key) || (want_usage && !usage);
    AccountRefreshPlan {
        key,
        usage,
        reason: if dropped {
            Some(UsageSkipReason::Exhausted)
        } else {
            None
        },
    }
}

/// 判断 API Key 用量刷新是否应跳过及原因
pub fn key_usage_skip_reason(
    entry: &KeyEntry,
    skip_exhausted: bool,
    now: i64,
) -> Option<UsageSkipReason> {
    if is_key_trashed(entry) {
        return Some(UsageSkipReason::Invalid);
    }
    if key_issue_of(entry).is_some_and(is_permanent_failure) {
        return Some(UsageSkipReason::Invalid);
    }
    if skip_exhausted && is_key_usage_exhausted(entry, now) {
        return Some(UsageSkipReason::Exhausted);
    }
    None
}

/// 按最久未检查优先排序，返回账号 ID 列表
pub fn oldest_checked_first(accounts: &[Account]) -> Vec<String> {
    let mut list: Vec<&Account> = accounts.iter().collect();
    list.sort_by_key(|a| a.last_checked_at.unwrap_or(0));
    list.into_iter().map(|a| a.id.clone()).collect()
}

/// 从设置同步下一次到期时间（不打断仍在倒计时且间隔未变的计划）
pub fn sync_schedule_from_settings() {
    let settings = get_settings();
    let now = now_ms();
    let changed = {
        let mut g = state().lock().unwrap();

        let key_min = (settings.key_refresh_interval as i64).max(1);
        if !settings.auto_refresh {
            g.next_key_refresh_at = None;
            g.applied_key_interval = key_min;
        } else if g.next_key_refresh_at.is_none() || g.applied_key_interval != key_min {
            g.applied_key_interval = key_min;
            let due = read_last_run(KEY_LAST_RUN_FIELD) + key_min * 60_000;
            g.next_key_refresh_at = Some(if due <= now { now } else { due });
        }

        let usage_min = (settings.usage_refresh_interval as i64).max(1);
        if !settings.auto_refresh_usage {
            g.next_usage_refresh_at = None;
            g.applied_usage_interval = usage_min;
        } else if g.next_usage_refresh_at.is_none() || g.applied_usage_interval != usage_min {
            g.applied_usage_interval = usage_min;
            let due = read_last_run(USAGE_LAST_RUN_FIELD) + usage_min * 60_000;
            g.next_usage_refresh_at = Some(if due <= now { now } else { due });
        }
        true
    };
    if changed {
        emit_tick();
    }
}

/// 手动全量刷新后重置对应轮次倒计时，避免立刻再次触发自动刷新
pub fn mark_manual_full_refresh(kind: BatchKind) {
    let settings = get_settings();
    let now = now_ms();
    {
        let mut g = state().lock().unwrap();
        match kind {
            BatchKind::Refresh => {
                mark_last_run(KEY_LAST_RUN_FIELD);
                let interval = (settings.key_refresh_interval as i64).max(1) * 60_000;
                g.applied_key_interval = (settings.key_refresh_interval as i64).max(1);
                g.next_key_refresh_at = if settings.auto_refresh {
                    Some(now + interval)
                } else {
                    None
                };
            }
            BatchKind::Check => {
                mark_last_run(USAGE_LAST_RUN_FIELD);
                let interval = (settings.usage_refresh_interval as i64).max(1) * 60_000;
                g.applied_usage_interval = (settings.usage_refresh_interval as i64).max(1);
                g.next_usage_refresh_at = if settings.auto_refresh_usage {
                    Some(now + interval)
                } else {
                    None
                };
            }
            BatchKind::Both => {
                mark_last_run(KEY_LAST_RUN_FIELD);
                mark_last_run(USAGE_LAST_RUN_FIELD);
                let k_iv = (settings.key_refresh_interval as i64).max(1);
                let u_iv = (settings.usage_refresh_interval as i64).max(1);
                g.applied_key_interval = k_iv;
                g.applied_usage_interval = u_iv;
                g.next_key_refresh_at = if settings.auto_refresh {
                    Some(now + k_iv * 60_000)
                } else {
                    None
                };
                g.next_usage_refresh_at = if settings.auto_refresh_usage {
                    Some(now + u_iv * 60_000)
                } else {
                    None
                };
            }
        }
    }
    emit_tick();
}

struct RateGate {
    lane: AccountLane,
    every: usize,
    wait_ms: u64,
    inner: tokio::sync::Mutex<GateInner>,
}

struct GateInner {
    completed_since_pause: usize,
    active_waiters: usize,
    paused_until: Option<i64>,
}

impl RateGate {
    fn new(lane: AccountLane, every: usize, wait_ms: u64) -> Self {
        Self {
            lane,
            every,
            wait_ms,
            inner: tokio::sync::Mutex::new(GateInner {
                completed_since_pause: 0,
                active_waiters: 0,
                paused_until: None,
            }),
        }
    }

    fn is_aborted(&self) -> bool {
        let g = state().lock().unwrap();
        match self.lane {
            AccountLane::Key => g.key.aborted,
            AccountLane::Usage => g.usage.aborted,
        }
    }

    fn set_throttle_until(&self, until: Option<i64>) {
        {
            let mut g = state().lock().unwrap();
            let ctrl = match self.lane {
                AccountLane::Key => &mut g.key,
                AccountLane::Usage => &mut g.usage,
            };
            ctrl.state.throttle_until = until;
        }
        emit_tick();
    }

    async fn enter(&self) -> bool {
        if self.every == 0 || self.wait_ms == 0 {
            return !self.is_aborted();
        }
        loop {
            if self.is_aborted() {
                return false;
            }
            let wait_until = {
                let mut g = self.inner.lock().await;
                if let Some(until) = g.paused_until {
                    if until > now_ms() {
                        Some(until)
                    } else {
                        g.paused_until = None;
                        self.set_throttle_until(None);
                        g.active_waiters += 1;
                        None
                    }
                } else {
                    g.active_waiters += 1;
                    None
                }
            };

            let Some(until) = wait_until else {
                return !self.is_aborted();
            };

            let remaining = (until - now_ms()).max(0) as u64;
            let step = remaining.min(250);
            tokio::time::sleep(std::time::Duration::from_millis(step)).await;
        }
    }

    async fn leave(&self) {
        if self.every == 0 || self.wait_ms == 0 {
            return;
        }
        let mut trigger_pause = None;
        {
            let mut g = self.inner.lock().await;
            g.active_waiters = g.active_waiters.saturating_sub(1);
            g.completed_since_pause += 1;
            if g.completed_since_pause >= self.every && g.paused_until.is_none() {
                g.completed_since_pause = 0;
                let until = now_ms() + self.wait_ms as i64;
                g.paused_until = Some(until);
                trigger_pause = Some(until);
            }
        }
        if let Some(until) = trigger_pause {
            log(
                "info",
                &format!(
                    "[Account] 频率限制：每刷新 {} 个暂停 {}s",
                    self.every,
                    self.wait_ms / 1000
                ),
            );
            self.set_throttle_until(Some(until));
        }
    }
}

async fn stop_lane_and_wait(lane: AccountLane) {
    let was_running = {
        let mut g = state().lock().unwrap();
        let ctrl = match lane {
            AccountLane::Key => &mut g.key,
            AccountLane::Usage => &mut g.usage,
        };
        if ctrl.state.running {
            ctrl.aborted = true;
            ctrl.state.aborting = true;
            true
        } else {
            false
        }
    };
    if !was_running {
        return;
    }
    emit_tick();
    loop {
        let still_running = {
            let g = state().lock().unwrap();
            match lane {
                AccountLane::Key => g.key.state.running,
                AccountLane::Usage => g.usage.state.running,
            }
        };
        if !still_running {
            break;
        }
        tokio::select! {
            _ = lane_notify(lane).notified() => {}
            _ = tokio::time::sleep(std::time::Duration::from_millis(120)) => {}
        }
    }
}

fn lane_of_kind(kind: BatchKind) -> AccountLane {
    match kind {
        BatchKind::Refresh | BatchKind::Both => AccountLane::Key,
        BatchKind::Check => AccountLane::Usage,
    }
}

fn is_full_refresh_running() -> bool {
    let g = state().lock().unwrap();
    g.key.state.running && g.key.state.task_type == "account-full-refresh"
}

/// 更新单个账号的刷新密钥结果回主存储
fn apply_token_refresh_result(id: &str, res: &Result<crate::types::RefreshTokenResult, String>) {
    let mut data = get_account_data();
    let Some(acc) = data.accounts.iter_mut().find(|a| a.id == id) else {
        return;
    };
    match res {
        Ok(r) => {
            acc.credentials.access_token = r.access_token.clone();
            if !r.refresh_token.is_empty() {
                acc.credentials.refresh_token = r.refresh_token.clone();
            }
            acc.credentials.expires_at = now_ms() + r.expires_in * 1000;
            if acc.status == "expired" || acc.status == "error" {
                acc.status = "active".to_string();
                acc.last_error = None;
            }
        }
        Err(err) => {
            acc.status = if err.contains("banned") || err.contains("封禁") {
                "banned".to_string()
            } else if is_credential_rejected(err) {
                "error".to_string()
            } else {
                acc.status.clone()
            };
            acc.last_error = Some(err.clone());
        }
    }
    acc.last_checked_at = Some(now_ms());
    set_account_data(data);
}

/// 更新单个账号的用量检查结果回主存储
fn apply_check_status_result(
    id: &str,
    res: &Result<crate::types::AccountSnapshot, crate::accounts::CheckStatusError>,
) {
    let mut data = get_account_data();
    let Some(acc) = data.accounts.iter_mut().find(|a| a.id == id) else {
        return;
    };
    let now = now_ms();
    match res {
        Ok(snap) => {
            if !snap.email.is_empty() {
                acc.email = snap.email.clone();
            }
            if snap.user_id.is_some() {
                acc.user_id = snap.user_id.clone();
            }
            if let Some(ref arn) = snap.profile_arn {
                if !arn.is_empty() {
                    acc.profile_arn = Some(arn.clone());
                }
            }
            if let Some(ref at) = snap.access_token {
                acc.credentials.access_token = at.clone();
            }
            if let Some(ref rt) = snap.refresh_token {
                if !rt.is_empty() {
                    acc.credentials.refresh_token = rt.clone();
                }
            }
            if let Some(exp) = snap.expires_in {
                acc.credentials.expires_at = now + exp * 1000;
            }
            acc.subscription = snap.subscription.clone();
            acc.usage = snap.usage.clone();
            acc.status = if snap.usage.limit > 0.0 && snap.usage.current >= snap.usage.limit {
                "exhausted".to_string()
            } else {
                "active".to_string()
            };
            acc.last_error = None;
            acc.last_checked_at = Some(now);
            let acc_id = acc.id.clone();
            let usage_copy = acc.usage.clone();
            set_account_data(data);
            let _ = append_usage_point(&acc_id, &usage_copy);
        }
        Err(err) => {
            acc.status = if err.is_banned {
                "banned".to_string()
            } else {
                "error".to_string()
            };
            acc.last_error = Some(err.message.clone());
            acc.last_checked_at = Some(now);
            set_account_data(data);
        }
    }
}

/// 在后台执行批量账号刷新 / 校验任务（带通道占用协调、频率限制、并发限制与任务日志）
pub async fn run_batch_operation(
    ids: Vec<String>,
    kind: BatchKind,
    trigger: &str,
) -> BatchResult {
    if ids.is_empty() {
        return BatchResult::default();
    }

    // 接管对应通道
    match kind {
        BatchKind::Both => {
            stop_lane_and_wait(AccountLane::Key).await;
            stop_lane_and_wait(AccountLane::Usage).await;
        }
        BatchKind::Check => {
            stop_lane_and_wait(AccountLane::Usage).await;
            if is_full_refresh_running() {
                stop_lane_and_wait(AccountLane::Key).await;
            }
        }
        BatchKind::Refresh => {
            stop_lane_and_wait(AccountLane::Key).await;
        }
    }

    let lane = lane_of_kind(kind);
    let run_id = NEXT_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let settings = get_settings();

    let (task_type, label, log_kind) = match kind {
        BatchKind::Refresh => ("account-key-refresh", "批量刷新密钥", "key"),
        BatchKind::Check => ("account-usage-refresh", "批量刷新用量", "usage"),
        BatchKind::Both => ("account-full-refresh", "批量刷新密钥与积分", "both"),
    };

    let log_id = Uuid::new_v4().to_string();
    let started_at = now_ms();
    let task_log = Arc::new(Mutex::new(RefreshTaskLog {
        id: log_id.clone(),
        kind: log_kind.to_string(),
        trigger: trigger.to_string(),
        started_at,
        finished_at: None,
        total: ids.len() as i64,
        success: 0,
        failed: 0,
        key_count: RefreshStepCount::default(),
        usage_count: RefreshStepCount::default(),
        status: "running".to_string(),
        items: Vec::new(),
        extra: serde_json::Map::new(),
    }));

    {
        let initial_log = task_log.lock().unwrap().clone();
        upsert_refresh_task_log(initial_log.clone());
        emit(AppEvent::RefreshLogUpdated(Some(initial_log)));
    }

    {
        let mut g = state().lock().unwrap();
        let ctrl = match lane {
            AccountLane::Key => &mut g.key,
            AccountLane::Usage => &mut g.usage,
        };
        ctrl.aborted = false;
        ctrl.run_id = run_id;
        ctrl.state = LaneTaskState {
            running: true,
            task_type: task_type.to_string(),
            label: label.to_string(),
            total: ids.len(),
            done: 0,
            aborting: false,
            throttle_until: None,
            log_id: Some(log_id.clone()),
        };
    }
    emit_tick();

    let gate = Arc::new(RateGate::new(
        lane,
        settings.refresh_throttle_every as usize,
        (settings.refresh_throttle_wait_seconds as u64) * 1000,
    ));
    let sem = Arc::new(Semaphore::new(settings.concurrency.max(1) as usize));
    let result = Arc::new(Mutex::new(BatchResult::default()));

    let mut handles = Vec::with_capacity(ids.len());
    for (idx, id) in ids.iter().enumerate() {
        let sem = sem.clone();
        let gate = gate.clone();
        let id = id.clone();
        let result = result.clone();
        let task_log = task_log.clone();

        handles.push(spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return;
            };
            if idx > 0 && idx < 4 {
                tokio::time::sleep(std::time::Duration::from_millis((idx as u64) * STAGGER_MS))
                    .await;
            }
            if gate.is_aborted() {
                return;
            }
            if !gate.enter().await {
                return;
            }

            // 若另一条通道正在处理同一个账号则等待其释放
            loop {
                let aborted_early;
                let busy = {
                    let mut g = state().lock().unwrap();
                    let aborted = match lane {
                        AccountLane::Key => g.key.aborted,
                        AccountLane::Usage => g.usage.aborted,
                    };
                    if aborted {
                        aborted_early = true;
                        false
                    } else if !g.in_flight_ids.contains(&id) {
                        g.in_flight_ids.insert(id.clone());
                        aborted_early = false;
                        false
                    } else {
                        aborted_early = false;
                        true
                    }
                };
                if aborted_early {
                    gate.leave().await;
                    return;
                }
                if !busy {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            }

            let acc_opt = {
                let arc = get_account_data_arc();
                arc.accounts.iter().find(|a| a.id == id).cloned()
            };
            let email = acc_opt
                .as_ref()
                .map(|a| a.email.clone())
                .unwrap_or_else(|| id.clone());

            let (key_step, usage_step) = if let Some(mut acc) = acc_opt {
                match kind {
                    BatchKind::Refresh => {
                        let res = refresh_account_token(&acc).await;
                        apply_token_refresh_result(&id, &res);
                        let step = match res {
                            Ok(_) => RefreshStepResult {
                                ok: true,
                                error: None,
                            },
                            Err(e) => RefreshStepResult {
                                ok: false,
                                error: Some(e),
                            },
                        };
                        (Some(step), None)
                    }
                    BatchKind::Check => {
                        let res = check_account_status(&acc).await;
                        apply_check_status_result(&id, &res);
                        let step = match res {
                            Ok(_) => RefreshStepResult {
                                ok: true,
                                error: None,
                            },
                            Err(e) => RefreshStepResult {
                                ok: false,
                                error: Some(e.message),
                            },
                        };
                        (None, Some(step))
                    }
                    BatchKind::Both => {
                        let kr = refresh_account_token(&acc).await;
                        apply_token_refresh_result(&id, &kr);
                        if let Ok(ref refreshed) = kr {
                            acc.credentials.access_token = refreshed.access_token.clone();
                            if !refreshed.refresh_token.is_empty() {
                                acc.credentials.refresh_token = refreshed.refresh_token.clone();
                            }
                            acc.credentials.expires_at = now_ms() + refreshed.expires_in * 1000;
                        }
                        let k_step = match kr {
                            Ok(_) => RefreshStepResult {
                                ok: true,
                                error: None,
                            },
                            Err(e) => RefreshStepResult {
                                ok: false,
                                error: Some(e),
                            },
                        };
                        let ur = check_account_status(&acc).await;
                        apply_check_status_result(&id, &ur);
                        let u_step = match ur {
                            Ok(_) => RefreshStepResult {
                                ok: true,
                                error: None,
                            },
                            Err(e) => RefreshStepResult {
                                ok: false,
                                error: Some(e.message),
                            },
                        };
                        (Some(k_step), Some(u_step))
                    }
                }
            } else {
                (
                    None,
                    Some(RefreshStepResult {
                        ok: false,
                        error: Some("账号不存在".to_string()),
                    }),
                )
            };

            let mut errs = Vec::new();
            if let Some(ref k) = key_step {
                if !k.ok {
                    if let Some(ref e) = k.error {
                        errs.push(e.clone());
                    }
                }
            }
            if let Some(ref u) = usage_step {
                if !u.ok {
                    if let Some(ref e) = u.error {
                        errs.push(e.clone());
                    }
                }
            }
            let item_ok = errs.is_empty();
            let err_joined = if errs.is_empty() {
                None
            } else {
                Some(errs.join("；"))
            };

            {
                let mut res_g = result.lock().unwrap();
                if item_ok {
                    res_g.success += 1;
                } else {
                    res_g.failed += 1;
                    if let Some(ref e) = err_joined {
                        res_g.messages.push(format!("{email}：{e}"));
                    }
                }
            }

            {
                let mut lg = task_log.lock().unwrap();
                if item_ok {
                    lg.success += 1;
                } else {
                    lg.failed += 1;
                }
                if let Some(ref k) = key_step {
                    if k.ok {
                        lg.key_count.ok += 1;
                    } else {
                        lg.key_count.fail += 1;
                    }
                }
                if let Some(ref u) = usage_step {
                    if u.ok {
                        lg.usage_count.ok += 1;
                    } else {
                        lg.usage_count.fail += 1;
                    }
                }
                lg.items.push(RefreshTaskItem {
                    account_id: id.clone(),
                    email,
                    ok: item_ok,
                    error: err_joined,
                    key: key_step,
                    usage: usage_step,
                    at: now_ms(),
                });
                let snapshot_log = lg.clone();
                drop(lg);
                upsert_refresh_task_log(snapshot_log.clone());
                emit(AppEvent::RefreshLogUpdated(Some(snapshot_log)));
            }

            {
                let mut g = state().lock().unwrap();
                g.in_flight_ids.remove(&id);
                let ctrl = match lane {
                    AccountLane::Key => &mut g.key,
                    AccountLane::Usage => &mut g.usage,
                };
                ctrl.state.done += 1;
            }
            gate.leave().await;
            emit_tick();
        }));
    }

    for h in handles {
        let _ = h.await;
    }

    let was_aborted = gate.is_aborted();
    let final_res = {
        let mut g = result.lock().unwrap();
        g.aborted = was_aborted;
        g.clone()
    };

    {
        let mut lg = task_log.lock().unwrap();
        lg.status = if was_aborted { "aborted" } else { "done" }.to_string();
        lg.finished_at = Some(now_ms());
        let snapshot_log = lg.clone();
        drop(lg);
        upsert_refresh_task_log(snapshot_log.clone());
        emit(AppEvent::RefreshLogUpdated(Some(snapshot_log)));
    }

    {
        let mut g = state().lock().unwrap();
        let ctrl = match lane {
            AccountLane::Key => &mut g.key,
            AccountLane::Usage => &mut g.usage,
        };
        if ctrl.run_id == run_id {
            ctrl.state = LaneTaskState::default();
            ctrl.aborted = false;
        }
    }
    lane_notify(lane).notify_waiters();
    emit_tick();

    log(
        "info",
        &format!(
            "[Account] {label}结束：共 {}，成功 {}，失败 {}{}",
            ids.len(),
            final_res.success,
            final_res.failed,
            if was_aborted { "（已终止）" } else { "" }
        ),
    );
    final_res
}

/// 手动或自动触发一轮「刷即将过期密钥」或「刷全部有效账号用量」
pub async fn trigger_auto_round(lane: AccountLane, trigger: &str) {
    match lane {
        AccountLane::Key => {
            let settings = get_settings();
            let renewal_on = settings.proactive_renewal_enabled;
            let now = now_ms();
            let data = get_account_data_arc();
            let mut skipped_exhausted = 0usize;
            let soon: Vec<Account> = data
                .accounts
                .iter()
                .filter(|a| {
                    if is_account_trashed(a)
                        || a.status == "banned"
                        || (renewal_on && a.is_active)
                        || (a.credentials.expires_at - now) >= AUTO_REFRESH_WINDOW_MS
                    {
                        return false;
                    }
                    let plan = account_refresh_plan(
                        a,
                        true,
                        false,
                        settings.skip_exhausted_account_key,
                        settings.skip_exhausted_account_usage,
                        now,
                    );
                    if !plan.key {
                        if plan.reason == Some(UsageSkipReason::Exhausted) {
                            skipped_exhausted += 1;
                        }
                        return false;
                    }
                    true
                })
                .cloned()
                .collect();
            let ids = oldest_checked_first(&soon);
            if ids.is_empty() {
                if skipped_exhausted > 0 {
                    log(
                        "info",
                        &format!(
                            "[AutoRefresh] 本轮跳过 {skipped_exhausted} 个额度耗尽账号，没有需要刷新密钥的账号"
                        ),
                    );
                } else {
                    log("info", "[AutoRefresh] 本轮没有即将过期的账号，跳过密钥刷新");
                }
                return;
            }
            if skipped_exhausted > 0 {
                log(
                    "info",
                    &format!(
                        "[AutoRefresh] 开始刷新密钥：{} 个账号（跳过 {skipped_exhausted} 个额度耗尽账号）",
                        ids.len()
                    ),
                );
            }
            run_batch_operation(ids, BatchKind::Refresh, trigger).await;
        }
        AccountLane::Usage => {
            let settings = get_settings();
            let now = now_ms();
            let data = get_account_data_arc();
            let mut skipped_invalid = 0usize;
            let mut skipped_exhausted = 0usize;
            let runnable: Vec<Account> = data
                .accounts
                .iter()
                .filter(|a| {
                    if is_account_trashed(a) {
                        return false;
                    }
                    let plan = account_refresh_plan(
                        a,
                        false,
                        true,
                        settings.skip_exhausted_account_key,
                        settings.skip_exhausted_account_usage,
                        now,
                    );
                    match plan.reason {
                        Some(UsageSkipReason::Invalid) => {
                            skipped_invalid += 1;
                            false
                        }
                        Some(UsageSkipReason::Exhausted) => {
                            skipped_exhausted += 1;
                            false
                        }
                        None => plan.usage,
                    }
                })
                .cloned()
                .collect();
            let ids = oldest_checked_first(&runnable);
            if ids.is_empty() {
                return;
            }
            let mut notes = Vec::new();
            if skipped_invalid > 0 {
                notes.push(format!("{skipped_invalid} 个封禁或凭证失效"));
            }
            if skipped_exhausted > 0 {
                notes.push(format!("{skipped_exhausted} 个额度已用完"));
            }
            let suffix = if notes.is_empty() {
                String::new()
            } else {
                format!("（跳过 {}）", notes.join("、"))
            };
            log(
                "info",
                &format!("[AutoRefresh] 开始刷新用量：{} 个账号{suffix}", ids.len()),
            );
            run_batch_operation(ids, BatchKind::Check, trigger).await;
        }
    }
}

/// 启动后台每秒 tick 自动刷新循环（仅启动一次）
pub fn start_scheduler() {
    {
        let mut g = state().lock().unwrap();
        if g.loop_started {
            return;
        }
        g.loop_started = true;
    }

    // 初始化日志里残留的 running 记录
    let _ = get_refresh_task_logs();
    sync_schedule_from_settings();

    spawn(async {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(1));
        loop {
            ticker.tick().await;
            let now = now_ms();
            let settings = get_settings();

            let (run_key, run_usage) = {
                let mut g = state().lock().unwrap();
                let key_due = settings.auto_refresh
                    && g.next_key_refresh_at.map(|t| now >= t).unwrap_or(false)
                    && !g.auto_key_running
                    && !g.key.state.running;
                if key_due {
                    let iv = (settings.key_refresh_interval as i64).max(1) * 60_000;
                    g.auto_key_running = true;
                    g.next_key_refresh_at = Some(now + iv);
                }

                let mut usage_go = false;
                if settings.auto_refresh_usage
                    && g.next_usage_refresh_at.map(|t| now >= t).unwrap_or(false)
                {
                    let iv = (settings.usage_refresh_interval as i64).max(1) * 60_000;
                    let full_running =
                        g.key.state.running && g.key.state.task_type == "account-full-refresh";
                    if g.auto_usage_running || g.usage.state.running || full_running {
                        if let Some(mut due) = g.next_usage_refresh_at {
                            while due <= now {
                                due += iv;
                            }
                            g.next_usage_refresh_at = Some(due);
                        }
                    } else {
                        g.auto_usage_running = true;
                        g.next_usage_refresh_at = Some(now + iv);
                        usage_go = true;
                    }
                }
                (key_due, usage_go)
            };

            if run_key {
                spawn(async move {
                    trigger_auto_round(AccountLane::Key, "auto").await;
                    mark_last_run(KEY_LAST_RUN_FIELD);
                    let iv = (get_settings().key_refresh_interval as i64).max(1) * 60_000;
                    {
                        let mut g = state().lock().unwrap();
                        if let Some(next) = g.next_key_refresh_at {
                            if now_ms() >= next {
                                g.next_key_refresh_at = Some(now_ms() + iv);
                            }
                        }
                        g.auto_key_running = false;
                    }
                    emit_tick();
                });
            }

            if run_usage {
                spawn(async move {
                    trigger_auto_round(AccountLane::Usage, "auto").await;
                    mark_last_run(USAGE_LAST_RUN_FIELD);
                    let iv = (get_settings().usage_refresh_interval as i64).max(1) * 60_000;
                    {
                        let mut g = state().lock().unwrap();
                        if let Some(next) = g.next_usage_refresh_at {
                            if now_ms() >= next {
                                g.next_usage_refresh_at = Some(now_ms() + iv);
                            }
                        }
                        g.auto_usage_running = false;
                    }
                    emit_tick();
                });
            }
        }
    });
}
