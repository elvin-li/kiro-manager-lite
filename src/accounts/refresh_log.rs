use crate::store::aux::{read_aux_field, set_aux_field};
use crate::types::{RefreshTaskLog, REFRESH_TASK_LOG_LIMIT};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

const STORE_NAME: &str = "kiro-refresh-task-log";
const LOGS_KEY: &str = "logs";
const FLUSH_DELAY_MS: u64 = 1000;

struct RefreshLogRuntime {
    cache: Option<Vec<RefreshTaskLog>>,
    dirty: bool,
    flush_scheduled: bool,
}

static STATE: OnceLock<Mutex<RefreshLogRuntime>> = OnceLock::new();

fn state() -> &'static Mutex<RefreshLogRuntime> {
    STATE.get_or_init(|| {
        Mutex::new(RefreshLogRuntime {
            cache: None,
            dirty: false,
            flush_scheduled: false,
        })
    })
}

fn scope_of(kind: &str) -> &'static str {
    if kind == "apikey" {
        "apikey"
    } else {
        "account"
    }
}

fn mark_aborted(log: &mut RefreshTaskLog) {
    log.status = "aborted".to_string();
    if log.finished_at.is_none() {
        log.finished_at = Some(
            log.items
                .last()
                .map(|i| i.at)
                .unwrap_or(log.started_at),
        );
    }
}

fn trim_per_scope(list: Vec<RefreshTaskLog>) -> Vec<RefreshTaskLog> {
    let mut seen: HashMap<&'static str, usize> = HashMap::new();
    list.into_iter()
        .filter(|log| {
            let scope = scope_of(&log.kind);
            let count = seen.entry(scope).or_insert(0);
            *count += 1;
            *count <= REFRESH_TASK_LOG_LIMIT
        })
        .collect()
}

fn ensure_loaded(g: &mut RefreshLogRuntime) -> bool {
    if g.cache.is_none() {
        let mut loaded =
            read_aux_field::<Vec<RefreshTaskLog>>(STORE_NAME, LOGS_KEY).unwrap_or_default();
        let mut changed = false;
        for entry in &mut loaded {
            if entry.status == "running" {
                mark_aborted(entry);
                changed = true;
            }
        }
        g.cache = Some(loaded);
        return changed;
    }
    false
}

pub fn flush_refresh_task_log() {
    let to_write = {
        let mut g = state().lock().unwrap();
        g.flush_scheduled = false;
        if !g.dirty {
            return;
        }
        g.dirty = false;
        g.cache.clone()
    };
    if let Some(list) = to_write {
        set_aux_field(STORE_NAME, LOGS_KEY, &list);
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
        crate::runtime::spawn(async {
            tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS)).await;
            flush_refresh_task_log();
        });
    }
}

pub fn get_refresh_task_logs() -> Vec<RefreshTaskLog> {
    let (out, changed) = {
        let mut g = state().lock().unwrap();
        let changed = ensure_loaded(&mut g);
        (g.cache.clone().unwrap_or_default(), changed)
    };
    if changed {
        schedule_flush();
    }
    out
}

pub fn abort_stale_refresh_task_logs(keep_ids: &[String]) -> Vec<RefreshTaskLog> {
    let keep: HashSet<&str> = keep_ids.iter().map(String::as_str).collect();
    let (out, changed) = {
        let mut g = state().lock().unwrap();
        let mut changed = ensure_loaded(&mut g);
        if let Some(list) = g.cache.as_mut() {
            for entry in list.iter_mut() {
                if entry.status == "running" && !keep.contains(entry.id.as_str()) {
                    mark_aborted(entry);
                    changed = true;
                }
            }
        }
        (g.cache.clone().unwrap_or_default(), changed)
    };
    if changed {
        schedule_flush();
    }
    out
}

pub fn upsert_refresh_task_log(entry: RefreshTaskLog) {
    if entry.id.is_empty() {
        return;
    }
    {
        let mut g = state().lock().unwrap();
        let _ = ensure_loaded(&mut g);
        let mut list = g.cache.take().unwrap_or_default();
        if let Some(pos) = list.iter().position(|l| l.id == entry.id) {
            list[pos] = entry;
        } else {
            list.insert(0, entry);
        }
        g.cache = Some(trim_per_scope(list));
    }
    schedule_flush();
}

pub fn clear_refresh_task_logs(scope: Option<&str>) -> usize {
    let (count, to_write) = {
        let mut g = state().lock().unwrap();
        let _ = ensure_loaded(&mut g);
        let list = g.cache.take().unwrap_or_default();
        let before = list.len();
        let keep = match scope {
            Some(s) if s == "account" || s == "apikey" => list
                .into_iter()
                .filter(|l| scope_of(&l.kind) != s)
                .collect(),
            _ => Vec::new(),
        };
        let count = before - keep.len();
        g.cache = Some(keep.clone());
        g.dirty = false;
        g.flush_scheduled = false;
        (count, keep)
    };
    set_aux_field(STORE_NAME, LOGS_KEY, &to_write);
    count
}

/// Evict cached refresh logs when clean on disk.
pub fn evict_cache_if_clean() {
    let mut g = state().lock().unwrap();
    if !g.dirty && !g.flush_scheduled {
        g.cache = None;
    }
}

/// Trim oversized per-item details on old completed tasks to bound memory.
pub fn trim_completed_details() {
    let changed = {
        let mut g = state().lock().unwrap();
        let Some(list) = g.cache.as_mut() else {
            return;
        };
        let mut modified = false;
        for (idx, log) in list.iter_mut().enumerate() {
            if idx >= 5 && log.status != "running" && log.items.len() > 200 {
                log.items.truncate(200);
                log.items.shrink_to_fit();
                modified = true;
            }
        }
        modified
    };
    if changed {
        schedule_flush();
    }
}
