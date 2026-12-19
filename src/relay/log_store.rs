use crate::events::{emit, AppEvent};
use crate::store::get_data_dir;
use crate::types::RelayLogEntry;
use crate::utils::write_file_atomic_sync;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

pub const RELAY_LOG_CAPACITY: usize = 1000;
const FLUSH_DELAY_MS: u64 = 1_500;
const LOG_FILENAME: &str = "relay-logs.json";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RelayLogStats {
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub succeeded: u64,
    #[serde(default)]
    pub failed: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RelayLogFileSchema {
    #[serde(default)]
    logs: Vec<RelayLogEntry>,
    #[serde(default)]
    stats: RelayLogStats,
}

struct RelayLogState {
    loaded: bool,
    logs: Vec<RelayLogEntry>,
    stats: RelayLogStats,
    next_id: u64,
    generation: u64,
    dirty: bool,
    flush_scheduled: bool,
    flush_gen: u64,
}

impl Default for RelayLogState {
    fn default() -> Self {
        Self {
            loaded: false,
            logs: Vec::new(),
            stats: RelayLogStats::default(),
            next_id: 1,
            generation: 0,
            dirty: false,
            flush_scheduled: false,
            flush_gen: 0,
        }
    }
}

static STATE: OnceLock<Mutex<RelayLogState>> = OnceLock::new();

fn state() -> &'static Mutex<RelayLogState> {
    STATE.get_or_init(|| Mutex::new(RelayLogState::default()))
}

fn log_file_path() -> PathBuf {
    get_data_dir().join(LOG_FILENAME)
}

fn ensure_loaded(g: &mut RelayLogState) {
    if g.loaded {
        return;
    }
    g.loaded = true;
    let file = log_file_path();
    let Ok(bytes) = std::fs::read(&file) else {
        return;
    };
    let Ok(mut parsed) = serde_json::from_slice::<RelayLogFileSchema>(&bytes) else {
        return;
    };
    parsed.logs.truncate(RELAY_LOG_CAPACITY);
    let mut changed = false;
    let mut max_id = 0u64;
    for entry in &mut parsed.logs {
        if entry.id > max_id {
            max_id = entry.id;
        }
        if entry.state == "pending" || entry.state == "streaming" {
            changed = true;
            entry.state = "error".to_string();
            if entry.error.as_deref().unwrap_or("").is_empty() {
                entry.error = Some("应用退出时请求尚未完成".to_string());
            }
        }
    }
    if parsed.stats.requests == 0 && !parsed.logs.is_empty() {
        changed = true;
        parsed.stats.requests = parsed.logs.len() as u64;
        parsed.stats.succeeded = parsed.logs.iter().filter(|e| e.state == "success").count() as u64;
        parsed.stats.failed = parsed.logs.iter().filter(|e| e.state == "error").count() as u64;
    }
    g.logs = parsed.logs;
    g.stats = parsed.stats;
    g.next_id = max_id + 1;
    if changed {
        g.dirty = true;
    }
}

fn schedule_flush_locked(g: &mut RelayLogState) {
    g.dirty = true;
    if g.flush_scheduled {
        return;
    }
    g.flush_scheduled = true;
    let gen = g.flush_gen;
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS)).await;
            let should = {
                let g = state().lock().unwrap();
                g.flush_scheduled && g.flush_gen == gen && g.dirty
            };
            if should {
                flush_relay_logs();
            }
        });
    } else {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS));
            let should = {
                let g = state().lock().unwrap();
                g.flush_scheduled && g.flush_gen == gen && g.dirty
            };
            if should {
                flush_relay_logs();
            }
        });
    }
}

pub fn init_relay_logs() {
    let should_flush = {
        let mut g = state().lock().unwrap();
        ensure_loaded(&mut g);
        g.dirty
    };
    if should_flush {
        flush_relay_logs();
    }
}

pub fn log_generation() -> u64 {
    state().lock().unwrap().generation
}

pub fn next_relay_log_id() -> u64 {
    let mut g = state().lock().unwrap();
    ensure_loaded(&mut g);
    let id = g.next_id;
    g.next_id = g.next_id.saturating_add(1);
    id
}

pub fn append_relay_log(entry: RelayLogEntry) {
    let emit_entry = entry.clone();
    {
        let mut g = state().lock().unwrap();
        ensure_loaded(&mut g);
        if entry.id >= g.next_id {
            g.next_id = entry.id.saturating_add(1);
        }
        g.stats.requests = g.stats.requests.saturating_add(1);
        g.logs.insert(0, entry);
        if g.logs.len() > RELAY_LOG_CAPACITY {
            g.logs.truncate(RELAY_LOG_CAPACITY);
        }
        schedule_flush_locked(&mut g);
    }
    emit(AppEvent::RelayLogUpdated(Some(emit_entry)));
}

pub fn update_relay_log(entry: RelayLogEntry) {
    let emit_entry = entry.clone();
    {
        let mut g = state().lock().unwrap();
        ensure_loaded(&mut g);
        let mut prev_state: Option<String> = None;
        if let Some(existing) = g.logs.iter_mut().find(|e| e.id == entry.id) {
            prev_state = Some(existing.state.clone());
            *existing = entry.clone();
        } else {
            g.logs.insert(0, entry.clone());
            if g.logs.len() > RELAY_LOG_CAPACITY {
                g.logs.truncate(RELAY_LOG_CAPACITY);
            }
        }
        let finished_now = matches!(entry.state.as_str(), "success" | "error")
            && !matches!(prev_state.as_deref(), Some("success" | "error"));
        if finished_now {
            if entry.state == "success" {
                g.stats.succeeded = g.stats.succeeded.saturating_add(1);
                g.stats.input_tokens = g
                    .stats
                    .input_tokens
                    .saturating_add(entry.input_tokens.unwrap_or(0));
                g.stats.output_tokens = g
                    .stats
                    .output_tokens
                    .saturating_add(entry.output_tokens.unwrap_or(0));
                g.stats.cache_read_tokens = g
                    .stats
                    .cache_read_tokens
                    .saturating_add(entry.cache_read_tokens.unwrap_or(0));
                g.stats.cache_write_tokens = g
                    .stats
                    .cache_write_tokens
                    .saturating_add(entry.cache_write_tokens.unwrap_or(0));
            } else {
                g.stats.failed = g.stats.failed.saturating_add(1);
            }
            schedule_flush_locked(&mut g);
        }
    }
    emit(AppEvent::RelayLogUpdated(Some(emit_entry)));
}

pub fn get_relay_logs(limit: Option<usize>) -> Vec<RelayLogEntry> {
    let mut g = state().lock().unwrap();
    ensure_loaded(&mut g);
    match limit {
        Some(n) => g.logs.iter().take(n).cloned().collect(),
        None => g.logs.clone(),
    }
}

pub fn get_relay_log_stats() -> RelayLogStats {
    let mut g = state().lock().unwrap();
    ensure_loaded(&mut g);
    g.stats.clone()
}

pub fn clear_relay_logs() {
    {
        let mut g = state().lock().unwrap();
        ensure_loaded(&mut g);
        g.generation = g.generation.wrapping_add(1);
        g.logs.clear();
        g.stats = RelayLogStats::default();
        g.dirty = true;
    }
    flush_relay_logs();
    emit(AppEvent::RelayLogUpdated(None));
}

pub fn flush_relay_logs() {
    let payload = {
        let mut g = state().lock().unwrap();
        g.flush_scheduled = false;
        g.flush_gen = g.flush_gen.wrapping_add(1);
        if !g.loaded || !g.dirty {
            return;
        }
        g.dirty = false;
        RelayLogFileSchema {
            logs: g.logs.iter().take(RELAY_LOG_CAPACITY).cloned().collect(),
            stats: g.stats.clone(),
        }
    };
    if let Ok(bytes) = serde_json::to_vec(&payload) {
        let _ = write_file_atomic_sync(&log_file_path(), &bytes);
    }
}
