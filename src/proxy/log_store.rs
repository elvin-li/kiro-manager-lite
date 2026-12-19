use crate::store::aux::{read_aux_value, write_aux_value};
use crate::types::ProxyLogEntry;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, OnceLock};

pub const LOG_CAPACITY: usize = 300;
const FLUSH_DELAY_MS: u64 = 1_500;
const LOG_STORE_NAME: &str = "kiro-proxy-logs";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProxyStats {
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub succeeded: u64,
    #[serde(default)]
    pub failed: u64,
    #[serde(default)]
    pub credits: f64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_creation_tokens: u64,
}

pub fn empty_stats() -> ProxyStats {
    ProxyStats::default()
}

type LogSourceFn = Arc<dyn Fn() -> (Vec<ProxyLogEntry>, ProxyStats) + Send + Sync>;

#[derive(Default)]
struct FlushState {
    scheduled: bool,
    generation: u64,
    source: Option<LogSourceFn>,
}

static STATE: OnceLock<Mutex<FlushState>> = OnceLock::new();

fn state() -> &'static Mutex<FlushState> {
    STATE.get_or_init(|| Mutex::new(FlushState::default()))
}

pub fn bind_proxy_log_source<F>(read: F)
where
    F: Fn() -> (Vec<ProxyLogEntry>, ProxyStats) + Send + Sync + 'static,
{
    let mut g = state().lock().unwrap();
    g.source = Some(Arc::new(read));
}

pub fn load_proxy_logs() -> (Vec<ProxyLogEntry>, ProxyStats) {
    let root = read_aux_value(LOG_STORE_NAME);
    let mut logs = Vec::new();
    if let Some(arr) = root.get("logs").and_then(|v| v.as_array()) {
        for raw in arr.iter().take(LOG_CAPACITY) {
            if let Ok(mut entry) = serde_json::from_value::<ProxyLogEntry>(raw.clone()) {
                if entry.state == "pending" || entry.state == "streaming" {
                    entry.state = "error".to_string();
                    if entry.error.as_deref().unwrap_or("").is_empty() {
                        entry.error = Some("应用退出时请求尚未完成".to_string());
                    }
                }
                logs.push(entry);
            }
        }
    }

    let stats = root
        .get("stats")
        .and_then(|v| serde_json::from_value::<ProxyStats>(v.clone()).ok())
        .unwrap_or_else(empty_stats);

    (logs, stats)
}

pub fn flush_proxy_logs() {
    let source = {
        let mut g = state().lock().unwrap();
        g.scheduled = false;
        g.generation = g.generation.wrapping_add(1);
        g.source.clone()
    };
    let Some(read) = source else {
        return;
    };
    let (mut logs, stats) = read();
    if logs.len() > LOG_CAPACITY {
        logs.truncate(LOG_CAPACITY);
    }
    let val = json!({
        "logs": logs,
        "stats": stats,
    });
    if val != Value::Null {
        write_aux_value(LOG_STORE_NAME, &val);
    }
}

pub fn schedule_proxy_log_flush() {
    let generation = {
        let mut g = state().lock().unwrap();
        if g.scheduled {
            return;
        }
        g.scheduled = true;
        g.generation
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS)).await;
            let should_flush = {
                let g = state().lock().unwrap();
                g.scheduled && g.generation == generation
            };
            if should_flush {
                flush_proxy_logs();
            }
        });
    } else {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS));
            let should_flush = {
                let g = state().lock().unwrap();
                g.scheduled && g.generation == generation
            };
            if should_flush {
                flush_proxy_logs();
            }
        });
    }
}
