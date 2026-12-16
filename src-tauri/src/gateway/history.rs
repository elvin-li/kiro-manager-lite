use crate::store::aux::{read_aux_value, write_aux_value};
use crate::types::{GatewayCallPoint, KeyGatewayUsageStats};
use crate::utils::now_ms;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const STORE_NAME: &str = "kiro-gateway-history";
const MAX_POINTS_PER_KEY: usize = 5_000;
const FLUSH_DELAY_MS: u64 = 1_000;
const MINUTE_MS: i64 = 60_000;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct HistorySchema {
    #[serde(default)]
    totals: HashMap<String, KeyGatewayUsageStats>,
    #[serde(default)]
    points: HashMap<String, Vec<GatewayCallPoint>>,
}

#[derive(Default)]
struct HistoryRuntime {
    loaded: bool,
    totals: HashMap<String, KeyGatewayUsageStats>,
    points: HashMap<String, Vec<GatewayCallPoint>>,
    dirty: bool,
    flush_scheduled: bool,
}

static STATE: OnceLock<Mutex<HistoryRuntime>> = OnceLock::new();

fn state() -> &'static Mutex<HistoryRuntime> {
    STATE.get_or_init(|| Mutex::new(HistoryRuntime::default()))
}

fn ensure_loaded(g: &mut HistoryRuntime) {
    if g.loaded {
        return;
    }
    let raw = read_aux_value(STORE_NAME);
    let parsed: HistorySchema = serde_json::from_value(raw).unwrap_or_default();
    g.totals = parsed.totals;
    g.points = parsed.points;
    g.loaded = true;
}

fn round6(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

/// Immediately persist pending history changes to disk and clear dirty state.
pub fn flush_gateway_history() {
    let snapshot = {
        let mut g = state().lock().unwrap();
        g.flush_scheduled = false;
        if !g.loaded || !g.dirty {
            return;
        }
        g.dirty = false;
        HistorySchema {
            totals: g.totals.clone(),
            points: g.points.clone(),
        }
    };
    if let Ok(val) = serde_json::to_value(snapshot) {
        write_aux_value(STORE_NAME, &val);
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
    if !should_spawn {
        return;
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async {
            tokio::time::sleep(Duration::from_millis(FLUSH_DELAY_MS)).await;
            flush_gateway_history();
        });
    } else {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(FLUSH_DELAY_MS));
            flush_gateway_history();
        });
    }
}

pub fn get_totals(key_id: &str) -> KeyGatewayUsageStats {
    let mut g = state().lock().unwrap();
    ensure_loaded(&mut g);
    g.totals.get(key_id).cloned().unwrap_or_default()
}

pub fn get_all_totals() -> HashMap<String, KeyGatewayUsageStats> {
    let mut g = state().lock().unwrap();
    ensure_loaded(&mut g);
    g.totals.clone()
}

pub fn set_totals(key_id: &str, next: KeyGatewayUsageStats) {
    {
        let mut g = state().lock().unwrap();
        ensure_loaded(&mut g);
        g.totals.insert(key_id.to_string(), next);
    }
    schedule_flush();
}

pub fn get_points(key_id: &str) -> Vec<GatewayCallPoint> {
    let mut g = state().lock().unwrap();
    ensure_loaded(&mut g);
    g.points.get(key_id).cloned().unwrap_or_default()
}

/// Accumulate request/success/credit deltas into the minute bucket containing `at`.
/// `at` must be the request start timestamp so requests and outcomes align in the same bucket.
pub fn add_point(
    key_id: &str,
    requests_delta: u64,
    succeeded_delta: u64,
    credits_delta: f64,
    at: Option<i64>,
) {
    if key_id.is_empty() {
        return;
    }
    let ts = at.unwrap_or_else(now_ms);
    let bucket = ts.div_euclid(MINUTE_MS) * MINUTE_MS;

    {
        let mut g = state().lock().unwrap();
        ensure_loaded(&mut g);
        let list = g.points.entry(key_id.to_string()).or_default();

        let target_idx = if list.last().map(|p| p.at == bucket).unwrap_or(false) {
            Some(list.len() - 1)
        } else {
            list.iter().position(|p| p.at == bucket)
        };

        if let Some(idx) = target_idx {
            let target = &mut list[idx];
            target.requests += requests_delta;
            target.succeeded += succeeded_delta;
            target.credits = round6(target.credits + credits_delta);
        } else {
            let point = GatewayCallPoint {
                at: bucket,
                requests: requests_delta,
                succeeded: succeeded_delta,
                credits: round6(credits_delta),
            };
            if list.last().map(|last| bucket > last.at).unwrap_or(true) {
                list.push(point);
            } else {
                let idx = list
                    .iter()
                    .position(|p| p.at > bucket)
                    .unwrap_or(list.len());
                list.insert(idx, point);
            }
        }

        if list.len() > MAX_POINTS_PER_KEY {
            let excess = list.len() - MAX_POINTS_PER_KEY;
            list.drain(0..excess);
        }
    }

    schedule_flush();
}

/// Clear cumulative totals and point history for one key, or all keys when `None`.
pub fn clear_gateway_history(key_id: Option<&str>) {
    {
        let mut g = state().lock().unwrap();
        ensure_loaded(&mut g);
        match key_id {
            Some(id) => {
                g.totals.remove(id);
                g.points.remove(id);
            }
            None => {
                g.totals.clear();
                g.points.clear();
            }
        }
        g.dirty = true;
    }
    flush_gateway_history();
}

/// Remove persisted gateway history for keys no longer present.
pub fn prune_gateway_history(keep_key_ids: &[String]) -> usize {
    let keep: HashSet<&str> = keep_key_ids.iter().map(String::as_str).collect();
    let removed = {
        let mut g = state().lock().unwrap();
        ensure_loaded(&mut g);
        let t_before = g.totals.len();
        g.totals.retain(|id, _| keep.contains(id.as_str()));
        let p_before = g.points.len();
        g.points.retain(|id, _| keep.contains(id.as_str()));
        let count = (t_before - g.totals.len()) + (p_before - g.points.len());
        if count > 0 {
            g.dirty = true;
        }
        count
    };
    if removed > 0 {
        flush_gateway_history();
    }
    removed
}
