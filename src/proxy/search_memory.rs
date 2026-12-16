use crate::proxy::convert::NormMessage;
use crate::utils::now_ms;
use regex::{Captures, Regex};
use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex, OnceLock};

const TTL_MS: i64 = 6 * 60 * 60 * 1000;
const MAX_ENTRIES: usize = 200;
const MARKER_PREFIX: &str = "> 已联网搜索：";

struct SearchEntry {
    query: String,
    text: String,
    at: i64,
}

static MEMORY: OnceLock<Mutex<VecDeque<SearchEntry>>> = OnceLock::new();

fn memory() -> &'static Mutex<VecDeque<SearchEntry>> {
    MEMORY.get_or_init(|| Mutex::new(VecDeque::new()))
}

pub fn search_marker(query: &str) -> String {
    format!("{MARKER_PREFIX}{query}")
}

pub fn remember_search(query: &str, text: &str) {
    let key = query.trim();
    if key.is_empty() {
        return;
    }
    let now = now_ms();
    let mut q = memory().lock().unwrap();
    q.retain(|item| item.query != key);
    q.push_back(SearchEntry {
        query: key.to_string(),
        text: text.to_string(),
        at: now,
    });
    while let Some(front) = q.front() {
        if q.len() <= MAX_ENTRIES && now - front.at <= TTL_MS {
            break;
        }
        q.pop_front();
    }
}

pub fn restore_search_results(messages: &mut [NormMessage]) -> usize {
    static MARKER_PATTERN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^(?:> 已联网搜索：|\[web_search\] )(.+)$").unwrap());

    let now = now_ms();
    let mut restored = 0usize;
    let q = memory().lock().unwrap();

    for message in messages.iter_mut() {
        if message.role != "assistant" || message.text.is_empty() {
            continue;
        }
        let replaced = MARKER_PATTERN.replace_all(&message.text, |caps: &Captures| {
            let line = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            let query = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
            if let Some(hit) = q.iter().find(|e| e.query == query) {
                if now - hit.at <= TTL_MS {
                    restored += 1;
                    return format!("{line}\n\n{}\n", hit.text);
                }
            }
            line.to_string()
        });
        if let std::borrow::Cow::Owned(next) = replaced {
            message.text = next;
        }
    }
    restored
}
