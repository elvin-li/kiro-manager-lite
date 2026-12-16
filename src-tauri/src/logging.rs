use crate::types::{LogCounts, LogEntry, LogQuery, LogQueryResult};
use crate::utils::now_ms;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Emitter};

const MEMORY_CAPACITY: usize = 50_000;
const LINES_PER_FILE: usize = 5_000;
const KEEP_FILES: usize = 10;
const FLUSH_INTERVAL_MS: u64 = 800;
const NOTIFY_DEBOUNCE_MS: u64 = 250;
const MAX_MESSAGE_LENGTH: usize = 4_000;

struct LoggerInner {
    buffer: Vec<Option<LogEntry>>,
    write_index: usize,
    stored: usize,
    next_id: u64,
    counts: [usize; 4], // debug, info, warn, error
    category_counts: HashMap<String, usize>,
    pending: Vec<LogEntry>,
    current_file: Option<PathBuf>,
    current_lines: usize,
    log_dir: PathBuf,
    app: Option<AppHandle>,
    notify_scheduled: bool,
}

static LOGGER: OnceLock<Arc<Mutex<LoggerInner>>> = OnceLock::new();
static FLUSH_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn level_index(level: &str) -> usize {
    match level {
        "debug" => 0,
        "info" => 1,
        "warn" => 2,
        "error" => 3,
        _ => 1,
    }
}

fn split_category(raw: &str) -> (String, String) {
    if let Some(rest) = raw.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let cat = &rest[..end];
            if !cat.is_empty() && cat.chars().count() <= 24 {
                let msg = rest[end + 1..].trim_start();
                let final_msg = if msg.is_empty() { raw } else { msg };
                return (cat.to_string(), final_msg.to_string());
            }
        }
    }
    ("App".to_string(), raw.to_string())
}

fn state() -> &'static Arc<Mutex<LoggerInner>> {
    LOGGER.get_or_init(|| {
        let fallback = crate::store::default_electron_user_data_dir().join("logs");
        Arc::new(Mutex::new(LoggerInner {
            buffer: vec![None; MEMORY_CAPACITY],
            write_index: 0,
            stored: 0,
            next_id: 1,
            counts: [0; 4],
            category_counts: HashMap::new(),
            pending: Vec::new(),
            current_file: None,
            current_lines: 0,
            log_dir: fallback,
            app: None,
            notify_scheduled: false,
        }))
    })
}

pub fn init_logger(app: AppHandle, log_dir: PathBuf) {
    let inner = state().clone();
    {
        let mut g = inner.lock().unwrap();
        g.log_dir = log_dir;
        g.app = Some(app);
    }
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(FLUSH_INTERVAL_MS));
        loop {
            interval.tick().await;
            flush_async().await;
        }
    });
}

pub fn get_log_dir() -> PathBuf {
    state().lock().unwrap().log_dir.clone()
}

pub fn log(level: &str, raw: &str) {
    let text = if raw.chars().count() > MAX_MESSAGE_LENGTH {
        let prefix: String = raw.chars().take(MAX_MESSAGE_LENGTH).collect();
        format!("{prefix}…（已截断）")
    } else {
        raw.to_string()
    };
    let (category, message) = split_category(&text);

    // Mirror to stderr/stdout in debug or terminal launches
    eprintln!("[{level}] [{category}] {message}");

    let (should_spawn_notify, app_opt) = {
        let mut g = state().lock().unwrap();
        let idx = g.write_index;
        let id = g.next_id;
        g.next_id += 1;

        let entry = LogEntry {
            id,
            at: now_ms(),
            level: level.to_string(),
            category: category.clone(),
            message,
        };

        if let Some(replaced) = g.buffer[idx].take() {
            let li = level_index(&replaced.level);
            g.counts[li] = g.counts[li].saturating_sub(1);
            if let Some(c) = g.category_counts.get_mut(&replaced.category) {
                if *c <= 1 {
                    g.category_counts.remove(&replaced.category);
                } else {
                    *c -= 1;
                }
            }
        } else {
            g.stored += 1;
        }

        g.buffer[idx] = Some(entry.clone());
        g.write_index = (idx + 1) % MEMORY_CAPACITY;
        g.counts[level_index(level)] += 1;
        *g.category_counts.entry(category).or_insert(0) += 1;
        g.pending.push(entry);

        if !g.notify_scheduled && g.app.is_some() {
            g.notify_scheduled = true;
            (true, g.app.clone())
        } else {
            (false, None)
        }
    };

    if should_spawn_notify {
        if let Some(app) = app_opt {
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(NOTIFY_DEBOUNCE_MS)).await;
                let total = {
                    let mut g = state().lock().unwrap();
                    g.notify_scheduled = false;
                    g.stored
                };
                let _ = app.emit("log:appended", total);
            });
        }
    }
}

fn new_file_name(dir: &Path) -> PathBuf {
    let stamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let safe = stamp.replace([':', '.'], "-");
    dir.join(format!("app-{safe}.log"))
}

fn prune_files_sync(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.starts_with("app-") && name.ends_with(".log"))
        .collect();
    files.sort();
    let remove_count = files.len().saturating_sub(KEEP_FILES);
    for stale in files.into_iter().take(remove_count) {
        let _ = std::fs::remove_file(dir.join(stale));
    }
}

fn write_batch_sync(batch: Vec<LogEntry>) {
    if batch.is_empty() {
        return;
    }
    let (dir, mut current_file, mut current_lines) = {
        let g = state().lock().unwrap();
        (g.log_dir.clone(), g.current_file.clone(), g.current_lines)
    };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let mut rest = batch.as_slice();
    while !rest.is_empty() {
        if current_file.is_none() || current_lines >= LINES_PER_FILE {
            current_file = Some(new_file_name(&dir));
            current_lines = 0;
            prune_files_sync(&dir);
        }
        let room = LINES_PER_FILE - current_lines;
        let take = rest.len().min(room);
        let (slice, next_rest) = rest.split_at(take);
        rest = next_rest;
        let mut text = String::new();
        for entry in slice {
            if let Ok(line) = serde_json::to_string(entry) {
                text.push_str(&line);
                text.push('\n');
            }
        }
        if let Some(ref file) = current_file {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
                let _ = f.write_all(text.as_bytes());
            }
        }
        current_lines += slice.len();
    }
    let mut g = state().lock().unwrap();
    g.current_file = current_file;
    g.current_lines = current_lines;
}

pub async fn flush_async() {
    let lock = FLUSH_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    let batch = {
        let mut g = state().lock().unwrap();
        if g.pending.is_empty() {
            return;
        }
        std::mem::take(&mut g.pending)
    };
    tokio::task::spawn_blocking(move || write_batch_sync(batch))
        .await
        .ok();
}

pub fn shutdown_logger_sync() {
    let batch = {
        let mut g = state().lock().unwrap();
        std::mem::take(&mut g.pending)
    };
    write_batch_sync(batch);
}

pub fn query_logs(query: Option<LogQuery>) -> LogQueryResult {
    let q = query.unwrap_or_default();
    let needle = q
        .keyword
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let level_set = q.levels.filter(|v| !v.is_empty());
    let category = q.category.filter(|s| !s.is_empty());
    let limit = q.limit.unwrap_or(1000);

    let g = state().lock().unwrap();
    let mut hits = Vec::new();
    let mut matched = 0usize;

    for i in 1..=g.stored {
        let idx = (g.write_index + MEMORY_CAPACITY - i) % MEMORY_CAPACITY;
        let Some(entry) = g.buffer[idx].as_ref() else {
            continue;
        };
        if let Some(ref levels) = level_set {
            if !levels.contains(&entry.level) {
                continue;
            }
        }
        if let Some(ref cat) = category {
            if &entry.category != cat {
                continue;
            }
        }
        if let Some(since) = q.since {
            if entry.at < since {
                continue;
            }
        }
        if let Some(ref n) = needle {
            let hay = format!("{} {}", entry.category, entry.message).to_lowercase();
            if !hay.contains(n) {
                continue;
            }
        }
        matched += 1;
        if hits.len() < limit {
            hits.push(entry.clone());
        }
    }
    hits.reverse();

    let mut categories: Vec<String> = g.category_counts.keys().cloned().collect();
    categories.sort();

    LogQueryResult {
        entries: hits,
        matched,
        total: g.stored,
        counts: LogCounts {
            debug: g.counts[0],
            info: g.counts[1],
            warn: g.counts[2],
            error: g.counts[3],
        },
        categories,
    }
}

pub async fn clear_logs() {
    let (dir, app) = {
        let mut g = state().lock().unwrap();
        for slot in &mut g.buffer {
            *slot = None;
        }
        g.write_index = 0;
        g.stored = 0;
        g.pending.clear();
        g.counts = [0; 4];
        g.category_counts.clear();
        g.current_file = None;
        g.current_lines = 0;
        (g.log_dir.clone(), g.app.clone())
    };

    if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            if let Ok(name) = entry.file_name().into_string() {
                if name.starts_with("app-") && name.ends_with(".log") {
                    let _ = tokio::fs::remove_file(entry.path()).await;
                }
            }
        }
    }

    if let Some(app) = app {
        let _ = app.emit("log:appended", 0usize);
    }
}

pub fn export_logs(query: Option<LogQuery>) -> String {
    let mut q = query.unwrap_or_default();
    q.limit = Some(MEMORY_CAPACITY);
    let res = query_logs(Some(q));
    res.entries
        .into_iter()
        .map(|e| {
            let iso = chrono::DateTime::from_timestamp_millis(e.at)
                .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                .unwrap_or_default();
            format!(
                "{iso} [{}] [{}] {}",
                e.level.to_uppercase(),
                e.category,
                e.message
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}
