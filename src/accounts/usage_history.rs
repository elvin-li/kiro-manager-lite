use crate::store::aux::{read_aux_field, set_aux_field};
use crate::types::{AccountUsage, UsageHistoryEntry};
use crate::utils::now_ms;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

const STORE_NAME: &str = "kiro-usage-history";
const HISTORY_KEY: &str = "history";
const MAX_ENTRIES_PER_ACCOUNT: usize = 2000;
const EPSILON: f64 = 1e-6;
const FLUSH_DELAY_MS: u64 = 1000;
const HALF_HOUR_MS: i64 = 30 * 60_000;
const HOUR_MS: i64 = 60 * 60_000;

type HistoryMap = HashMap<String, Vec<UsageHistoryEntry>>;

struct UsageHistoryRuntime {
    cache: Option<HistoryMap>,
    dirty: bool,
    flush_scheduled: bool,
}

static STATE: OnceLock<Mutex<UsageHistoryRuntime>> = OnceLock::new();

fn state() -> &'static Mutex<UsageHistoryRuntime> {
    STATE.get_or_init(|| {
        Mutex::new(UsageHistoryRuntime {
            cache: None,
            dirty: false,
            flush_scheduled: false,
        })
    })
}

fn ensure_loaded(g: &mut UsageHistoryRuntime) -> &mut HistoryMap {
    if g.cache.is_none() {
        let loaded = read_aux_field::<HistoryMap>(STORE_NAME, HISTORY_KEY).unwrap_or_default();
        g.cache = Some(loaded);
    }
    g.cache.as_mut().unwrap()
}

pub fn flush_usage_history() {
    let to_write = {
        let mut g = state().lock().unwrap();
        g.flush_scheduled = false;
        if !g.dirty {
            return;
        }
        g.dirty = false;
        g.cache.clone()
    };
    if let Some(map) = to_write {
        set_aux_field(STORE_NAME, HISTORY_KEY, &map);
    }
}

fn schedule_flush() {
    let should_spawn = {
        let mut g = state().lock().unwrap();
        g.dirty = true;
        if g.flush_scheduled {
            false
        } else {
            g.flush_scheduled = true;
            true
        }
    };
    if should_spawn {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async {
                tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS)).await;
                flush_usage_history();
            });
        } else {
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS));
                flush_usage_history();
            });
        }
    }
}

fn sum_bonuses(usage: &AccountUsage) -> (Option<f64>, Option<f64>) {
    let Some(bonuses) = usage.bonuses.as_ref().filter(|b| !b.is_empty()) else {
        return (None, None);
    };
    let mut current = 0.0;
    let mut limit = 0.0;
    for b in bonuses {
        current += b.current;
        limit += b.limit;
    }
    (Some(current), Some(limit))
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

pub fn get_usage_history(account_id: &str) -> Vec<UsageHistoryEntry> {
    let mut g = state().lock().unwrap();
    let map = ensure_loaded(&mut g);
    map.get(account_id).cloned().unwrap_or_default()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentUsage {
    pub m30: f64,
    pub m60: f64,
}

pub fn get_recent_usage(
    subject_ids: &[String],
    at_ms: Option<i64>,
) -> HashMap<String, RecentUsage> {
    let at = at_ms.unwrap_or_else(now_ms);
    let mut g = state().lock().unwrap();
    let all = ensure_loaded(&mut g);
    let mut result = HashMap::new();

    for id in subject_ids {
        let Some(entries) = all.get(id).filter(|e| !e.is_empty()) else {
            continue;
        };
        let mut m30 = 0.0;
        let mut m60 = 0.0;
        for entry in entries.iter().rev() {
            let age = at - entry.at;
            if age > HOUR_MS {
                break;
            }
            let delta = if entry.delta > 0.0 { entry.delta } else { 0.0 };
            m60 += delta;
            if age <= HALF_HOUR_MS {
                m30 += delta;
            }
        }
        result.insert(
            id.clone(),
            RecentUsage {
                m30: round6(m30),
                m60: round6(m60),
            },
        );
    }

    result
}

pub fn append_usage_point(account_id: &str, usage: &AccountUsage) -> bool {
    if account_id.is_empty() {
        return false;
    }
    let current = usage.current;
    let limit = usage.limit;

    let mut g = state().lock().unwrap();
    let all = ensure_loaded(&mut g);
    let entries = all.entry(account_id.to_string()).or_default();

    let delta = if let Some(last) = entries.last() {
        if (last.current - current).abs() < EPSILON && last.limit == limit {
            return false;
        }
        round6(current - last.current)
    } else {
        0.0
    };

    let (bonus_current, bonus_limit) = sum_bonuses(usage);
    entries.push(UsageHistoryEntry {
        at: if usage.last_updated > 0 {
            usage.last_updated
        } else {
            now_ms()
        },
        current,
        limit,
        percent_used: usage.percent_used,
        delta,
        base_current: usage.base_current,
        base_limit: usage.base_limit,
        free_trial_current: usage.free_trial_current,
        free_trial_limit: usage.free_trial_limit,
        bonus_current,
        bonus_limit,
    });

    if entries.len() > MAX_ENTRIES_PER_ACCOUNT {
        let excess = entries.len() - MAX_ENTRIES_PER_ACCOUNT;
        entries.drain(0..excess);
    }
    drop(g);
    schedule_flush();
    true
}

pub fn clear_usage_history(account_id: &str) -> usize {
    let (count, to_write) = {
        let mut g = state().lock().unwrap();
        let all = ensure_loaded(&mut g);
        let count = all.remove(account_id).map(|v| v.len()).unwrap_or(0);
        if count == 0 {
            return 0;
        }
        g.dirty = false;
        g.flush_scheduled = false;
        (count, g.cache.clone())
    };
    if let Some(map) = to_write {
        set_aux_field(STORE_NAME, HISTORY_KEY, &map);
    }
    count
}

pub fn prune_key_usage_history(keep_key_ids: &[String]) -> usize {
    let keep: HashSet<String> = keep_key_ids.iter().map(|id| format!("key:{id}")).collect();
    let (removed, to_write) = {
        let mut g = state().lock().unwrap();
        let all = ensure_loaded(&mut g);
        let before = all.len();
        all.retain(|k, _| !k.starts_with("key:") || keep.contains(k));
        let removed = before - all.len();
        if removed == 0 {
            return 0;
        }
        g.dirty = false;
        g.flush_scheduled = false;
        (removed, g.cache.clone())
    };
    if let Some(map) = to_write {
        set_aux_field(STORE_NAME, HISTORY_KEY, &map);
    }
    removed
}

pub fn prune_usage_history(keep_account_ids: &[String]) -> usize {
    let keep: HashSet<&str> = keep_account_ids.iter().map(String::as_str).collect();
    let (removed, to_write) = {
        let mut g = state().lock().unwrap();
        let all = ensure_loaded(&mut g);
        let before = all.len();
        all.retain(|k, _| k.starts_with("key:") || keep.contains(k.as_str()));
        let removed = before - all.len();
        if removed == 0 {
            return 0;
        }
        g.dirty = false;
        g.flush_scheduled = false;
        (removed, g.cache.clone())
    };
    if let Some(map) = to_write {
        set_aux_field(STORE_NAME, HISTORY_KEY, &map);
    }
    removed
}

/// Drop in-memory history cache when all changes are persisted on disk.
pub fn evict_cache_if_clean() {
    let mut g = state().lock().unwrap();
    if !g.dirty && !g.flush_scheduled {
        g.cache = None;
    }
}
