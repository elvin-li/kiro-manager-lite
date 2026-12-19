use crate::events::{emit, AppEvent};
use crate::runtime::{spawn, spawn_blocking};
use crate::types::{LogCounts, LogEntry, LogQuery, LogQueryResult};
use crate::utils::now_ms;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const MEMORY_CAPACITY: usize = 2_000;
const LINES_PER_FILE: usize = 5_000;
const KEEP_FILES: usize = 10;
const FLUSH_INTERVAL_MS: u64 = 800;
const NOTIFY_DEBOUNCE_MS: u64 = 250;
const MAX_MESSAGE_LENGTH: usize = 4_000;

#[derive(Debug, Clone, PartialEq, Eq)]
struct QueryCacheKey {
    needle: Option<String>,
    levels: Option<Vec<String>>,
    category: Option<String>,
    limit: usize,
}

struct QueryCache {
    key: QueryCacheKey,
    since: Option<i64>,
    first_id: u64,
    cursor: u64,
    matched: usize,
    hits: Vec<LogEntry>, // oldest -> newest, len <= key.limit
}

struct LoggerInner {
    buffer: VecDeque<LogEntry>,
    next_id: u64,
    ordered_from_id: u64,
    counts: [usize; 4], // debug, info, warn, error
    category_counts: HashMap<String, usize>,
    categories_cache: Vec<String>,
    categories_dirty: bool,
    query_cache: Option<QueryCache>,
    pending: Vec<LogEntry>,
    current_file: Option<PathBuf>,
    current_lines: usize,
    log_dir: PathBuf,
    initialized: bool,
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
            buffer: VecDeque::with_capacity(128),
            next_id: 1,
            ordered_from_id: 0,
            counts: [0; 4],
            category_counts: HashMap::new(),
            categories_cache: Vec::new(),
            categories_dirty: false,
            query_cache: None,
            pending: Vec::new(),
            current_file: None,
            current_lines: 0,
            log_dir: fallback,
            initialized: false,
            notify_scheduled: false,
        }))
    })
}

pub fn init_logger(log_dir: PathBuf) {
    let inner = state().clone();
    let should_start = {
        let mut g = inner.lock().unwrap();
        g.log_dir = log_dir;
        if g.initialized {
            false
        } else {
            g.initialized = true;
            true
        }
    };
    if should_start {
        spawn(async move {
            let mut interval =
                tokio::time::interval(std::time::Duration::from_millis(FLUSH_INTERVAL_MS));
            loop {
                interval.tick().await;
                flush_async().await;
            }
        });
    }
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

    #[cfg(debug_assertions)]
    eprintln!("[{level}] [{category}] {message}");

    let should_spawn_notify = {
        let mut g = state().lock().unwrap();
        let id = g.next_id;
        g.next_id += 1;

        let entry_at = now_ms();
        if let Some(last) = g.buffer.back() {
            if entry_at < last.at {
                g.ordered_from_id = id;
                g.query_cache = None;
            }
        }
        let entry = LogEntry {
            id,
            at: entry_at,
            level: level.to_string(),
            category: category.clone(),
            message,
        };

        if g.buffer.len() >= MEMORY_CAPACITY {
            if let Some(replaced) = g.buffer.pop_front() {
                let li = level_index(&replaced.level);
                g.counts[li] = g.counts[li].saturating_sub(1);
                if let Some(c) = g.category_counts.get_mut(&replaced.category) {
                    if *c <= 1 {
                        g.category_counts.remove(&replaced.category);
                        g.categories_dirty = true;
                    } else {
                        *c -= 1;
                    }
                }
                if let Some(ref mut qc) = g.query_cache {
                    if replaced.id >= qc.first_id {
                        let matched_removed = entry_matches_query(&replaced, &qc.key, qc.since);
                        if matched_removed {
                            qc.matched = qc.matched.saturating_sub(1);
                            if qc.hits.first().is_some_and(|e| e.id == replaced.id) {
                                qc.hits.remove(0);
                            }
                        }
                        qc.first_id = replaced.id + 1;
                    }
                }
            }
        }

        g.buffer.push_back(entry.clone());
        g.counts[level_index(level)] += 1;
        let is_new_cat = !g.category_counts.contains_key(&category);
        *g.category_counts.entry(category).or_insert(0) += 1;
        if is_new_cat {
            g.categories_dirty = true;
        }
        g.pending.push(entry);

        if !g.notify_scheduled && g.initialized {
            g.notify_scheduled = true;
            true
        } else {
            false
        }
    };

    if should_spawn_notify {
        spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(NOTIFY_DEBOUNCE_MS)).await;
            let total = {
                let mut g = state().lock().unwrap();
                g.notify_scheduled = false;
                g.buffer.len()
            };
            emit(AppEvent::LogAppended(total));
        });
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
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(file)
            {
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
    let _ = spawn_blocking(move || write_batch_sync(batch)).await;
}

pub fn shutdown_logger_sync() {
    let batch = {
        let mut g = state().lock().unwrap();
        std::mem::take(&mut g.pending)
    };
    write_batch_sync(batch);
}

fn contains_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> bool {
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let h = haystack.as_bytes();
        let n = needle_lower.as_bytes();
        if n.is_empty() {
            return true;
        }
        if n.len() > h.len() {
            return false;
        }
        return h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    haystack.to_lowercase().contains(needle_lower)
}

fn entry_matches_query(entry: &LogEntry, key: &QueryCacheKey, since: Option<i64>) -> bool {
    if let Some(ref levels) = key.levels {
        if !levels.contains(&entry.level) {
            return false;
        }
    }
    if let Some(ref cat) = key.category {
        if &entry.category != cat {
            return false;
        }
    }
    if let Some(s) = since {
        if entry.at < s {
            return false;
        }
    }
    if let Some(ref n) = key.needle {
        if !contains_ascii_case_insensitive(&entry.category, n)
            && !contains_ascii_case_insensitive(&entry.message, n)
        {
            return false;
        }
    }
    true
}

fn get_sorted_categories(g: &mut LoggerInner) -> Vec<String> {
    if g.categories_dirty {
        let mut cats: Vec<String> = g.category_counts.keys().cloned().collect();
        cats.sort();
        g.categories_cache = cats;
        g.categories_dirty = false;
    }
    g.categories_cache.clone()
}

pub fn query_logs(query: Option<LogQuery>) -> LogQueryResult {
    let q = query.unwrap_or_default();
    let needle = q
        .keyword
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let levels = q.levels.filter(|v| !v.is_empty());
    let category = q.category.filter(|s| !s.is_empty());
    let limit = q.limit.unwrap_or(1000);
    let since = q.since;
    let key = QueryCacheKey {
        needle,
        levels,
        category,
        limit,
    };

    let mut g = state().lock().unwrap();
    let total = g.buffer.len();
    let first_id = g.buffer.front().map(|e| e.id).unwrap_or(0);
    let cursor = g.buffer.back().map(|e| e.id).unwrap_or(0);
    let ordered = since.is_none() || first_id >= g.ordered_from_id;

    // 1. 命完全一致的缓存：无新日志写入且时间窗未变，O(1) 返回
    if let Some(ref qc) = g.query_cache {
        if qc.key == key && qc.since == since && qc.cursor == cursor && qc.first_id == first_id {
            let entries = qc.hits.clone();
            let matched = qc.matched;
            let counts = LogCounts {
                debug: g.counts[0],
                info: g.counts[1],
                warn: g.counts[2],
                error: g.counts[3],
            };
            let categories = get_sorted_categories(&mut g);
            return LogQueryResult {
                entries,
                matched,
                total,
                counts,
                categories,
            };
        }
    }

    // 2. 增量轮询：筛选条件与时间窗相同、缓冲区未发生清空回退时，只扫描新增条目
    let can_incremental = ordered
        && total > 0
        && g.query_cache.as_ref().is_some_and(|qc| {
            qc.key == key
                && qc.since == since
                && cursor > qc.cursor
                && qc.cursor >= first_id
        });

    if can_incremental {
        let prev_cursor = g.query_cache.as_ref().unwrap().cursor;
        let mut matched = g.query_cache.as_ref().unwrap().matched;
        let mut hits = g.query_cache.as_ref().unwrap().hits.clone();

        let start_idx = g.buffer.partition_point(|e| e.id <= prev_cursor);
        for entry in g.buffer.iter().skip(start_idx) {
            if entry_matches_query(entry, &key, since) {
                matched += 1;
                if limit > 0 {
                    hits.push(entry.clone());
                    if hits.len() > limit {
                        hits.remove(0);
                    }
                }
            }
        }

        let out_entries = hits.clone();
        g.query_cache = Some(QueryCache {
            key,
            since,
            first_id,
            cursor,
            matched,
            hits,
        });
        let counts = LogCounts {
            debug: g.counts[0],
            info: g.counts[1],
            warn: g.counts[2],
            error: g.counts[3],
        };
        let categories = get_sorted_categories(&mut g);
        return LogQueryResult {
            entries: out_entries,
            matched,
            total,
            counts,
            categories,
        };
    }

    // 3. 全量回退扫描（时间有序时利用 partition_point 跳过早于 since 的条目）
    let filtered = key.levels.is_some() || key.category.is_some() || key.needle.is_some();
    let start_idx = if ordered {
        match since {
            Some(s) => g.buffer.partition_point(|e| e.at < s),
            None => 0,
        }
    } else {
        0
    };
    let in_window = total.saturating_sub(start_idx);
    let mut hits = Vec::new();
    let mut matched = 0usize;

    if !filtered && ordered {
        let take = in_window.min(limit);
        for entry in g.buffer.iter().rev().take(take) {
            hits.push(entry.clone());
        }
        hits.reverse();
        matched = in_window;
    } else {
        for entry in g.buffer.iter().skip(start_idx).rev() {
            if !entry_matches_query(entry, &key, if ordered { None } else { since }) {
                continue;
            }
            matched += 1;
            if hits.len() < limit {
                hits.push(entry.clone());
            }
        }
        hits.reverse();
    }

    let out_entries = hits.clone();
    if ordered && total > 0 {
        g.query_cache = Some(QueryCache {
            key,
            since,
            first_id,
            cursor,
            matched,
            hits,
        });
    } else {
        g.query_cache = None;
    }

    let counts = LogCounts {
        debug: g.counts[0],
        info: g.counts[1],
        warn: g.counts[2],
        error: g.counts[3],
    };
    let categories = get_sorted_categories(&mut g);

    LogQueryResult {
        entries: out_entries,
        matched,
        total,
        counts,
        categories,
    }
}

pub async fn clear_logs() {
    let dir = {
        let mut g = state().lock().unwrap();
        g.buffer.clear();
        g.buffer.shrink_to(128);
        g.ordered_from_id = 0;
        g.pending.clear();
        g.counts = [0; 4];
        g.category_counts.clear();
        g.categories_cache.clear();
        g.categories_dirty = false;
        g.query_cache = None;
        g.current_file = None;
        g.current_lines = 0;
        g.log_dir.clone()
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

    emit(AppEvent::LogAppended(0));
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
