// API Key 用量批量刷新与定时调度器：从前端 stores/keys.ts 迁移到 Rust 后台任务
use crate::accounts::refresh_log::upsert_refresh_task_log;
pub use crate::accounts::scheduler::{
    before_reset, is_key_usage_exhausted, key_issue_of, key_usage_skip_reason, UsageSkipReason,
};
use crate::events::{emit, AppEvent};
use crate::gateway::service::{load_keys, sync_key_entry};
use crate::logging::log;
use crate::runtime::spawn;
use crate::store::aux::{read_aux_field, set_aux_field};
use crate::store::get_settings;
use crate::types::{
    is_key_trashed, KeyEntry, RefreshStepCount, RefreshStepResult, RefreshTaskItem, RefreshTaskLog,
};
use crate::utils::now_ms;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::Semaphore;
use uuid::Uuid;

const SCHEDULER_STORE: &str = "kiro-scheduler-state";
const LAST_RUN_FIELD: &str = "apiKeyUsageLastRun";
const STAGGER_MS: u64 = 400;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeySchedulerSnapshot {
    pub running: bool,
    pub total: usize,
    pub done: usize,
    pub aborting: bool,
    pub throttle_until: Option<i64>,
    pub next_usage_refresh_at: Option<i64>,
    pub log_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct KeyBatchResult {
    pub success: usize,
    pub failed: usize,
    pub skipped: usize,
    pub aborted: bool,
    pub error: Option<String>,
}

#[derive(Default)]
struct KeySchedulerRuntime {
    running: bool,
    total: usize,
    done: usize,
    aborting: bool,
    aborted: bool,
    run_id: u64,
    throttle_until: Option<i64>,
    next_usage_refresh_at: Option<i64>,
    applied_interval: i64,
    auto_running: bool,
    log_id: Option<String>,
    loop_started: bool,
}

static STATE: OnceLock<Mutex<KeySchedulerRuntime>> = OnceLock::new();
static NEXT_RUN_SEQ: AtomicU64 = AtomicU64::new(1);
static OP_NOTIFY: OnceLock<tokio::sync::Notify> = OnceLock::new();

fn state() -> &'static Mutex<KeySchedulerRuntime> {
    STATE.get_or_init(|| Mutex::new(KeySchedulerRuntime::default()))
}

fn op_notify() -> &'static tokio::sync::Notify {
    OP_NOTIFY.get_or_init(tokio::sync::Notify::new)
}

fn read_last_run() -> i64 {
    read_aux_field::<i64>(SCHEDULER_STORE, LAST_RUN_FIELD)
        .unwrap_or(0)
        .max(0)
}

fn mark_last_run() {
    set_aux_field(SCHEDULER_STORE, LAST_RUN_FIELD, &now_ms());
}

fn emit_tick() {
    emit(AppEvent::SchedulerTick);
}

pub fn scheduler_snapshot() -> KeySchedulerSnapshot {
    let g = state().lock().unwrap();
    KeySchedulerSnapshot {
        running: g.running,
        total: g.total,
        done: g.done,
        aborting: g.aborting,
        throttle_until: g.throttle_until,
        next_usage_refresh_at: g.next_usage_refresh_at,
        log_id: g.log_id.clone(),
    }
}

pub fn cancel_sync() {
    let changed = {
        let mut g = state().lock().unwrap();
        if g.running {
            g.aborted = true;
            g.aborting = true;
            true
        } else {
            false
        }
    };
    if changed {
        emit_tick();
    }
}

pub fn should_skip_key_usage_refresh(entry: &KeyEntry) -> bool {
    let settings = get_settings();
    key_usage_skip_reason(entry, settings.skip_exhausted_key_usage, now_ms()).is_some()
}

pub fn oldest_checked_first(keys: &[KeyEntry]) -> Vec<String> {
    let mut list: Vec<&KeyEntry> = keys.iter().collect();
    list.sort_by_key(|k| k.last_checked_at.unwrap_or(0));
    list.into_iter().map(|k| k.id.clone()).collect()
}

fn mask_key_label(entry: Option<&KeyEntry>, id: &str) -> String {
    let Some(e) = entry else {
        return id.to_string();
    };
    if let Some(ref email) = e.email {
        if !email.is_empty() {
            return email.clone();
        }
    }
    let key = &e.key;
    let chars: Vec<char> = key.chars().collect();
    if chars.len() > 16 {
        let head: String = chars[..10].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}…{tail}")
    } else {
        key.clone()
    }
}

pub fn sync_schedule_from_settings() {
    let settings = get_settings();
    let now = now_ms();
    let iv_min = (settings.api_key_usage_refresh_interval as i64).max(1);
    {
        let mut g = state().lock().unwrap();
        if !settings.auto_refresh_api_key_usage {
            g.next_usage_refresh_at = None;
            g.applied_interval = iv_min;
        } else if g.next_usage_refresh_at.is_none() || g.applied_interval != iv_min {
            g.applied_interval = iv_min;
            let due = read_last_run() + iv_min * 60_000;
            g.next_usage_refresh_at = Some(if due <= now { now } else { due });
        }
    }
    emit_tick();
}

pub fn mark_manual_full_sync() {
    let settings = get_settings();
    let iv_min = (settings.api_key_usage_refresh_interval as i64).max(1);
    mark_last_run();
    {
        let mut g = state().lock().unwrap();
        g.applied_interval = iv_min;
        g.next_usage_refresh_at = if settings.auto_refresh_api_key_usage {
            Some(now_ms() + iv_min * 60_000)
        } else {
            None
        };
    }
    emit_tick();
}

struct KeyRateGate {
    every: usize,
    wait_ms: u64,
    inner: tokio::sync::Mutex<GateInner>,
}

struct GateInner {
    completed: usize,
    paused_until: Option<i64>,
}

impl KeyRateGate {
    fn new(every: usize, wait_ms: u64) -> Self {
        Self {
            every,
            wait_ms,
            inner: tokio::sync::Mutex::new(GateInner {
                completed: 0,
                paused_until: None,
            }),
        }
    }

    fn is_aborted(&self) -> bool {
        state().lock().unwrap().aborted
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
                        state().lock().unwrap().throttle_until = None;
                        emit_tick();
                        None
                    }
                } else {
                    None
                }
            };
            let Some(until) = wait_until else {
                return !self.is_aborted();
            };
            let rem = (until - now_ms()).max(0) as u64;
            tokio::time::sleep(std::time::Duration::from_millis(rem.min(250))).await;
        }
    }

    async fn leave(&self) {
        if self.every == 0 || self.wait_ms == 0 {
            return;
        }
        let trigger = {
            let mut g = self.inner.lock().await;
            g.completed += 1;
            if g.completed >= self.every && g.paused_until.is_none() {
                g.completed = 0;
                let until = now_ms() + self.wait_ms as i64;
                g.paused_until = Some(until);
                Some(until)
            } else {
                None
            }
        };
        if let Some(until) = trigger {
            log(
                "info",
                &format!(
                    "[Key] 频率限制：每刷新 {} 个暂停 {}s",
                    self.every,
                    self.wait_ms / 1000
                ),
            );
            state().lock().unwrap().throttle_until = Some(until);
            emit_tick();
        }
    }
}

async fn stop_current_run_and_wait() {
    let was = {
        let mut g = state().lock().unwrap();
        if g.running {
            g.aborted = true;
            g.aborting = true;
            true
        } else {
            false
        }
    };
    if !was {
        return;
    }
    emit_tick();
    loop {
        if !state().lock().unwrap().running {
            break;
        }
        tokio::select! {
            _ = op_notify().notified() => {}
            _ = tokio::time::sleep(std::time::Duration::from_millis(120)) => {}
        }
    }
}

/// 批量同步指定 Key 列表用量
pub async fn sync_keys_batch(ids: Vec<String>, trigger: &str) -> KeyBatchResult {
    if ids.is_empty() {
        return KeyBatchResult::default();
    }
    stop_current_run_and_wait().await;

    let run_id = NEXT_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let settings = get_settings();
    let log_id = Uuid::new_v4().to_string();
    let task_log = Arc::new(Mutex::new(RefreshTaskLog {
        id: log_id.clone(),
        kind: "apikey".to_string(),
        trigger: trigger.to_string(),
        started_at: now_ms(),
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
        let snap = task_log.lock().unwrap().clone();
        upsert_refresh_task_log(snap.clone());
        emit(AppEvent::RefreshLogUpdated(Some(snap)));
    }

    {
        let mut g = state().lock().unwrap();
        g.running = true;
        g.total = ids.len();
        g.done = 0;
        g.aborting = false;
        g.aborted = false;
        g.run_id = run_id;
        g.throttle_until = None;
        g.log_id = Some(log_id);
    }
    emit_tick();

    let gate = Arc::new(KeyRateGate::new(
        settings.api_key_throttle_every as usize,
        (settings.api_key_throttle_wait_seconds as u64) * 1000,
    ));
    let sem = Arc::new(Semaphore::new(
        settings.api_key_refresh_concurrency.max(1) as usize
    ));
    let counts = Arc::new(Mutex::new((0usize, 0usize)));

    let keys_snapshot = load_keys();
    let label_map: Arc<std::collections::HashMap<String, String>> = Arc::new(
        keys_snapshot
            .keys
            .iter()
            .map(|k| (k.id.clone(), mask_key_label(Some(k), &k.id)))
            .collect(),
    );

    let mut handles = Vec::with_capacity(ids.len());
    for (idx, id) in ids.iter().enumerate() {
        let sem = sem.clone();
        let gate = gate.clone();
        let counts = counts.clone();
        let task_log = task_log.clone();
        let label_map = label_map.clone();
        let id = id.clone();

        handles.push(spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return;
            };
            if idx > 0 && idx < 4 {
                tokio::time::sleep(std::time::Duration::from_millis((idx as u64) * STAGGER_MS))
                    .await;
            }
            if !gate.enter().await {
                return;
            }

            let outcome = sync_key_entry(&id).await;
            let label = label_map.get(&id).cloned().unwrap_or_else(|| id.clone());
            {
                let mut c = counts.lock().unwrap();
                if outcome.ok {
                    c.0 += 1;
                } else {
                    c.1 += 1;
                }
            }
            {
                let mut lg = task_log.lock().unwrap();
                if outcome.ok {
                    lg.success += 1;
                    lg.usage_count.ok += 1;
                } else {
                    lg.failed += 1;
                    lg.usage_count.fail += 1;
                }
                let err_msg = if outcome.ok {
                    None
                } else {
                    Some(outcome.error.unwrap_or_else(|| "同步失败".to_string()))
                };
                lg.items.push(RefreshTaskItem {
                    account_id: id,
                    email: label,
                    ok: outcome.ok,
                    error: err_msg.clone(),
                    key: None,
                    usage: Some(RefreshStepResult {
                        ok: outcome.ok,
                        error: err_msg,
                    }),
                    at: now_ms(),
                });
                let snap = lg.clone();
                drop(lg);
                upsert_refresh_task_log(snap.clone());
                emit(AppEvent::RefreshLogUpdated(Some(snap)));
            }

            state().lock().unwrap().done += 1;
            gate.leave().await;
            emit_tick();
        }));
    }

    for h in handles {
        let _ = h.await;
    }

    let was_aborted = gate.is_aborted();
    let (success, failed) = *counts.lock().unwrap();
    {
        let mut lg = task_log.lock().unwrap();
        lg.status = if was_aborted { "aborted" } else { "done" }.to_string();
        lg.finished_at = Some(now_ms());
        let snap = lg.clone();
        drop(lg);
        upsert_refresh_task_log(snap.clone());
        emit(AppEvent::RefreshLogUpdated(Some(snap)));
    }

    {
        let mut g = state().lock().unwrap();
        if g.run_id == run_id {
            g.running = false;
            g.aborting = false;
            g.aborted = false;
            g.throttle_until = None;
            g.log_id = None;
        }
    }
    op_notify().notify_waiters();
    emit_tick();

    log(
        "info",
        &format!(
            "[Key] API Key 用量刷新结束：共 {}，成功 {success}，失败 {failed}{}",
            ids.len(),
            if was_aborted { "（已终止）" } else { "" }
        ),
    );
    KeyBatchResult {
        success,
        failed,
        skipped: 0,
        aborted: was_aborted,
        error: None,
    }
}

/// 刷新所有未失效、未进回收站且按策略未跳过的 API Key 用量
pub async fn sync_all_keys(trigger: &str) -> KeyBatchResult {
    let settings = get_settings();
    let now = now_ms();
    let data = load_keys();
    let live: Vec<&KeyEntry> = data
        .keys
        .iter()
        .filter(|k| !is_key_trashed(k))
        .collect();
    let mut skipped_invalid = 0usize;
    let mut skipped_exhausted = 0usize;
    let candidates: Vec<KeyEntry> = live
        .iter()
        .filter(|k| match key_usage_skip_reason(k, settings.skip_exhausted_key_usage, now) {
            Some(UsageSkipReason::Invalid) => {
                skipped_invalid += 1;
                false
            }
            Some(UsageSkipReason::Exhausted) => {
                skipped_exhausted += 1;
                false
            }
            None => true,
        })
        .map(|k| (*k).clone())
        .collect();
    let skipped = skipped_invalid + skipped_exhausted;
    let ids = oldest_checked_first(&candidates);
    let mut res = sync_keys_batch(ids, trigger).await;
    res.skipped = skipped;
    res
}

/// 启动 API Key 自动刷新后台循环
pub fn start_scheduler() {
    {
        let mut g = state().lock().unwrap();
        if g.loop_started {
            return;
        }
        g.loop_started = true;
    }

    sync_schedule_from_settings();

    spawn(async {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(1));
        loop {
            ticker.tick().await;
            let now = now_ms();
            let settings = get_settings();
            if !settings.auto_refresh_api_key_usage {
                continue;
            }
            let iv = (settings.api_key_usage_refresh_interval as i64).max(1) * 60_000;

            let should_run = {
                let mut g = state().lock().unwrap();
                let due = g.next_usage_refresh_at.map(|t| now >= t).unwrap_or(false);
                if !due {
                    false
                } else if g.auto_running || g.running {
                    if let Some(mut d) = g.next_usage_refresh_at {
                        while d <= now {
                            d += iv;
                        }
                        g.next_usage_refresh_at = Some(d);
                    }
                    false
                } else {
                    g.auto_running = true;
                    g.next_usage_refresh_at = Some(now + iv);
                    true
                }
            };

            if should_run {
                spawn(async move {
                    let res = sync_all_keys("auto").await;
                    if res.skipped > 0 {
                        log(
                            "info",
                            &format!(
                                "[ApiKeyAutoRefresh] 完成：成功 {}，失败 {}，跳过 {} 个凭证已失效的 Key",
                                res.success, res.failed, res.skipped
                            ),
                        );
                    }
                    mark_last_run();
                    let iv = (get_settings().api_key_usage_refresh_interval as i64).max(1) * 60_000;
                    {
                        let mut g = state().lock().unwrap();
                        if let Some(next) = g.next_usage_refresh_at {
                            if now_ms() >= next {
                                g.next_usage_refresh_at = Some(now_ms() + iv);
                            }
                        }
                        g.auto_running = false;
                    }
                    emit_tick();
                });
            }
        }
    });
}
