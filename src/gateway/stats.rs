use crate::gateway::history::{
    add_point, clear_gateway_history, get_all_totals, get_totals, set_totals,
};
use crate::logging::log;
use crate::net::event_stream::{json_of, take_frames, EventFrame};
use crate::types::KeyGatewayUsageStats;
use crate::utils::now_ms;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

const RPM_WINDOW_MS: i64 = 60_000;
const MAX_SSE_LINE: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatStreamFormat {
    EventStream,
    Sse,
}

#[derive(Default)]
struct StatsRuntime {
    recent_by_key: HashMap<String, Vec<i64>>,
    discarded_keys: HashSet<String>,
}

static STATE: OnceLock<Mutex<StatsRuntime>> = OnceLock::new();

fn state() -> &'static Mutex<StatsRuntime> {
    STATE.get_or_init(|| Mutex::new(StatsRuntime::default()))
}

fn is_discarded(key_id: &str) -> bool {
    state().lock().unwrap().discarded_keys.contains(key_id)
}

fn trim_recent(recent: &mut Vec<i64>, now: i64) {
    let cutoff = now - RPM_WINDOW_MS;
    let first_valid = recent
        .iter()
        .position(|&ts| ts >= cutoff)
        .unwrap_or(recent.len());
    if first_valid > 0 {
        recent.drain(0..first_valid);
    }
}

fn mutate<F>(key_id: &str, f: F) -> KeyGatewayUsageStats
where
    F: FnOnce(&mut KeyGatewayUsageStats),
{
    let mut s = get_totals(key_id);
    f(&mut s);
    set_totals(key_id, s.clone());
    s
}

/// Record an outgoing request attempt (chat requests and auxiliary requests tracked separately).
pub fn record_request(key_id: &str, is_chat: bool) {
    if is_discarded(key_id) {
        return;
    }
    if !is_chat {
        mutate(key_id, |s| s.aux_requests += 1);
        return;
    }
    let now = now_ms();
    mutate(key_id, |s| {
        s.requests += 1;
        s.last_request_at = Some(now);
    });
    let mut g = state().lock().unwrap();
    let recent = g.recent_by_key.entry(key_id.to_string()).or_default();
    recent.push(now);
    trim_recent(recent, now);
}

/// Record the HTTP outcome for a request attempt, attributing it to the start bucket.
pub fn record_response(key_id: &str, status: u16, is_chat: bool, started_at: Option<i64>) {
    if is_discarded(key_id) {
        return;
    }
    let ok = (200..300).contains(&status);
    if !is_chat {
        if !ok {
            mutate(key_id, |s| s.aux_failed += 1);
        }
        return;
    }
    mutate(key_id, |s| {
        if ok {
            s.succeeded += 1;
        } else {
            s.failed += 1;
        }
    });
    add_point(key_id, 1, if ok { 1 } else { 0 }, 0.0, started_at);
}

#[derive(Debug, Clone)]
struct MeteringReading {
    usage: f64,
    unit: Option<String>,
}

fn finite_f64(v: Option<&Value>) -> Option<f64> {
    v.and_then(|val| val.as_f64()).filter(|n| n.is_finite())
}

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(|val| val.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn payload_map(payload: &[u8]) -> Map<String, Value> {
    let json_map = json_of(payload);
    if !json_map.is_empty() {
        return json_map;
    }
    if !payload.is_empty() {
        if let Ok(Value::Object(map)) = ciborium::de::from_reader::<Value, _>(payload) {
            return map;
        }
    }
    Map::new()
}

fn apply_frame(s: &mut KeyGatewayUsageStats, frame: &EventFrame) -> bool {
    if frame.headers.get(":event-type").map(String::as_str) != Some("meteringEvent") {
        return false;
    }
    let body = payload_map(&frame.payload);
    if let Some(used) = finite_f64(body.get("usage")) {
        s.metered += used;
        if let Some(unit) = non_empty_str(body.get("unitPlural").or_else(|| body.get("unit"))) {
            s.metered_unit = Some(unit);
        }
        return true;
    }
    false
}

fn apply_metering(key_id: &str, readings: &[MeteringReading], started_at: Option<i64>) {
    mutate(key_id, |s| {
        let mut gained = 0.0;
        for r in readings {
            s.metered += r.usage;
            gained += r.usage;
            if let Some(unit) = &r.unit {
                s.metered_unit = Some(unit.clone());
            }
        }
        if gained > 0.0 {
            add_point(key_id, 0, 0, gained, started_at);
        }
    });
}

fn sse_metering(event: &Value) -> Option<MeteringReading> {
    let typ = event.get("type").and_then(|v| v.as_str())?;
    if typ != "response.completed" && typ != "response.incomplete" {
        return None;
    }
    let credits = event
        .get("response")
        .and_then(|r| r.get("usage"))
        .and_then(|u| u.get("kiro:credits"))?;
    let value = finite_f64(credits.get("value"))?;
    let unit = non_empty_str(credits.get("unit_plural").or_else(|| credits.get("unit")));
    Some(MeteringReading { usage: value, unit })
}

fn parse_sse_lines(
    text: &str,
    event_count: &mut usize,
    seen: &mut Vec<String>,
    seen_set: &mut HashSet<String>,
) -> Vec<MeteringReading> {
    let mut readings = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.trim_end();
        if !line.starts_with("data:") {
            continue;
        }
        let data = line[5..].trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        *event_count += 1;
        if let Some(typ) = event.get("type").and_then(|v| v.as_str()) {
            if seen_set.insert(typ.to_string()) {
                seen.push(typ.to_string());
            }
        }
        if let Some(reading) = sse_metering(&event) {
            readings.push(reading);
        }
    }
    readings
}

fn log_collected(key_id: &str, label: &str) {
    let s = get_totals(key_id);
    let unit_suffix = s
        .metered_unit
        .as_deref()
        .map(|u| format!(" {u}"))
        .unwrap_or_default();
    log(
        "info",
        &format!(
            "[GatewayStats] [{label}] 累计积分 {:.4}{unit_suffix}",
            s.metered
        ),
    );
}

enum CollectorInner {
    EventStream {
        buffer: Vec<u8>,
        hit: bool,
        frame_count: usize,
        byte_count: usize,
        encoding: String,
        seen: Vec<String>,
        seen_set: HashSet<String>,
    },
    Sse {
        pending: Vec<u8>,
        hit: bool,
        event_count: usize,
        byte_count: usize,
        encoding: String,
        gave_up: bool,
        seen: Vec<String>,
        seen_set: HashSet<String>,
    },
}

pub struct UsageCollector {
    key_id: String,
    label: String,
    started_at: Option<i64>,
    finished: bool,
    inner: CollectorInner,
}

impl UsageCollector {
    pub fn new(
        key_id: impl Into<String>,
        label: impl Into<String>,
        started_at: Option<i64>,
        format: ChatStreamFormat,
    ) -> Self {
        let inner = match format {
            ChatStreamFormat::EventStream => CollectorInner::EventStream {
                buffer: Vec::new(),
                hit: false,
                frame_count: 0,
                byte_count: 0,
                encoding: String::new(),
                seen: Vec::new(),
                seen_set: HashSet::new(),
            },
            ChatStreamFormat::Sse => CollectorInner::Sse {
                pending: Vec::new(),
                hit: false,
                event_count: 0,
                byte_count: 0,
                encoding: String::new(),
                gave_up: false,
                seen: Vec::new(),
                seen_set: HashSet::new(),
            },
        };
        Self {
            key_id: key_id.into(),
            label: label.into(),
            started_at,
            finished: false,
            inner,
        }
    }

    pub fn note_encoding(&mut self, value: &str) {
        match &mut self.inner {
            CollectorInner::EventStream { encoding, .. } => *encoding = value.to_string(),
            CollectorInner::Sse { encoding, .. } => *encoding = value.to_string(),
        }
    }

    pub fn feed(&mut self, chunk: &[u8]) {
        if is_discarded(&self.key_id) || chunk.is_empty() {
            return;
        }
        match &mut self.inner {
            CollectorInner::EventStream {
                buffer,
                hit,
                frame_count,
                byte_count,
                seen,
                seen_set,
                ..
            } => {
                *byte_count += chunk.len();
                buffer.extend_from_slice(chunk);
                let (frames, rest) = take_frames(buffer);
                *buffer = rest;
                if frames.is_empty() {
                    return;
                }
                *frame_count += frames.len();
                let mut metering = Vec::new();
                for frame in frames {
                    if let Some(typ) = frame.headers.get(":event-type") {
                        if seen_set.insert(typ.clone()) {
                            seen.push(typ.clone());
                        }
                        if typ == "meteringEvent" {
                            metering.push(frame);
                        }
                    }
                }
                if metering.is_empty() {
                    return;
                }
                mutate(&self.key_id, |s| {
                    let before = s.metered;
                    for frame in &metering {
                        if apply_frame(s, frame) {
                            *hit = true;
                        }
                    }
                    let gained = s.metered - before;
                    if gained > 0.0 {
                        add_point(&self.key_id, 0, 0, gained, self.started_at);
                    }
                });
            }
            CollectorInner::Sse {
                pending,
                hit,
                event_count,
                byte_count,
                gave_up,
                seen,
                seen_set,
                ..
            } => {
                if *gave_up {
                    return;
                }
                *byte_count += chunk.len();
                if let Some(last_nl) = chunk.iter().rposition(|&b| b == b'\n') {
                    let mut block = std::mem::take(pending);
                    block.extend_from_slice(&chunk[..last_nl]);
                    pending.extend_from_slice(&chunk[last_nl + 1..]);

                    let text = String::from_utf8_lossy(&block);
                    let readings =
                        parse_sse_lines(&text, event_count, seen, seen_set);
                    if !readings.is_empty() {
                        *hit = true;
                        apply_metering(&self.key_id, &readings, self.started_at);
                    }
                } else {
                    pending.extend_from_slice(chunk);
                }

                if pending.len() > MAX_SSE_LINE {
                    *gave_up = true;
                    pending.clear();
                }
            }
        }
    }

    pub fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if is_discarded(&self.key_id) {
            return;
        }
        match &mut self.inner {
            CollectorInner::EventStream {
                hit,
                frame_count,
                byte_count,
                encoding,
                seen,
                ..
            } => {
                if *hit {
                    log_collected(&self.key_id, &self.label);
                    return;
                }
                let enc_part = if encoding.is_empty() {
                    String::new()
                } else {
                    format!(" / content-encoding={encoding}")
                };
                let seen_part = if seen.is_empty() {
                    String::new()
                } else {
                    format!(" / 事件类型 {}", seen.join(","))
                };
                log(
                    "warn",
                    &format!(
                        "[GatewayStats] [{}] 未解析到积分计费事件（收到 {} 字节 / {} 帧{}{}）",
                        self.label, *byte_count, *frame_count, enc_part, seen_part
                    ),
                );
            }
            CollectorInner::Sse {
                pending,
                hit,
                event_count,
                byte_count,
                encoding,
                gave_up,
                seen,
                seen_set,
            } => {
                if !*gave_up && !pending.is_empty() {
                    let block = std::mem::take(pending);
                    let text = String::from_utf8_lossy(&block);
                    let readings = parse_sse_lines(&text, event_count, seen, seen_set);
                    if !readings.is_empty() {
                        *hit = true;
                        apply_metering(&self.key_id, &readings, self.started_at);
                    }
                }
                pending.clear();
                if *hit {
                    log_collected(&self.key_id, &self.label);
                    return;
                }
                let enc_part = if encoding.is_empty() {
                    String::new()
                } else {
                    format!(" / content-encoding={encoding}")
                };
                let seen_part = if seen.is_empty() {
                    String::new()
                } else {
                    let preview: Vec<&str> = seen.iter().take(12).map(String::as_str).collect();
                    format!(" / 事件类型 {}", preview.join(","))
                };
                log(
                    "warn",
                    &format!(
                        "[GatewayStats] [{}] 未解析到积分计费事件（SSE，收到 {} 字节 / {} 个事件{}{}）",
                        self.label, *byte_count, *event_count, enc_part, seen_part
                    ),
                );
            }
        }
    }
}

pub fn create_usage_collector(
    key_id: impl Into<String>,
    label: impl Into<String>,
    started_at: Option<i64>,
    format: ChatStreamFormat,
) -> UsageCollector {
    UsageCollector::new(key_id, label, started_at, format)
}

/// Snapshot of cumulative stats + live 1-minute RPM for every key.
pub fn get_gateway_stats() -> HashMap<String, KeyGatewayUsageStats> {
    let mut out = get_all_totals();
    let now = now_ms();
    let mut g = state().lock().unwrap();
    for (id, recent) in g.recent_by_key.iter_mut() {
        trim_recent(recent, now);
        if let Some(stats) = out.get_mut(id) {
            stats.rpm = recent.len() as u64;
        }
    }
    out
}

/// Permanently drop stats for a deleted key and tombstone it so in-flight
/// streams/retries do not write orphan stats back to disk.
pub fn discard_gateway_stats(key_id: &str) {
    if key_id.is_empty() {
        return;
    }
    {
        let mut g = state().lock().unwrap();
        g.discarded_keys.insert(key_id.to_string());
        g.recent_by_key.remove(key_id);
    }
    clear_gateway_history(Some(key_id));
}

pub fn reset_gateway_stats(key_id: Option<&str>) {
    {
        let mut g = state().lock().unwrap();
        match key_id {
            Some(id) => {
                g.recent_by_key.remove(id);
            }
            None => g.recent_by_key.clear(),
        }
    }
    clear_gateway_history(key_id);
}

pub fn clear_rpm_windows() {
    state().lock().unwrap().recent_by_key.clear();
}
