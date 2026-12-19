use crate::logging::log;
use crate::net::client;
use crate::store::{
    get_relay_provider, get_relay_providers, get_relay_server_config, get_relay_state,
    set_relay_current_id, set_relay_providers,
};
use crate::types::{
    RelayFetchedModel, RelayLatencyResult, RelayModel, RelayModelFetchResult, RelayProvider,
    RelayProviderInput, RelayState, RELAY_EFFORT_LEVELS, RELAY_PROTOCOLS,
};
use crate::utils::now_ms;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, USER_AGENT};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};
use url::Url;
use uuid::Uuid;

pub const RELAY_USER_AGENT: &str = "Kiro-Manager-Lite";
const FETCH_TIMEOUT_MS: u64 = 15_000;
const LATENCY_TIMEOUT_MS: u64 = 8_000;
pub const RELAY_CONTEXT_WINDOW_MAX: u64 = 100_000_000;
pub const RELAY_MODEL_NAME_MAX: usize = 80;
pub const GPT_CONTEXT_WINDOW_CAP: u64 = 272_000;

/// Known Anthropic-compatible subpath suffixes (ordered longest-first).
pub const KNOWN_COMPAT_SUFFIXES: &[&str] = &[
    "/api/claudecode",
    "/api/anthropic",
    "/apps/anthropic",
    "/api/coding",
    "/claudecode",
    "/anthropic",
    "/step_plan",
    "/coding",
    "/claude",
];

pub const NON_CHAT_ENDPOINT_TYPES: &[&str] = &[
    "image-generation",
    "openai-video",
    "embeddings",
    "jina-rerank",
];

const ENDPOINT_SUFFIXES: &[&str] = &["/chat/completions", "/responses", "/messages", "/models"];

/// Client-facing display label only; never use for routing or saved IDs.
pub fn relay_display_name(id: &str, name: Option<&str>) -> String {
    let text = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.trim());
    let lower = text.to_ascii_lowercase();
    if lower == "kml"
        || lower.starts_with("kml-")
        || lower.starts_with("kml ")
        || lower.starts_with("kml\t")
    {
        return text.to_string();
    }
    if text.chars().any(char::is_whitespace) {
        format!("kml {text}")
    } else {
        format!("kml-{text}")
    }
}

/// Normalize a model ID for metadata lookup (mirrors cc-switch normalizeModelsDevModelId).
pub fn normalize_model_id(model_id: &str) -> String {
    let after_slash = match model_id.rfind('/') {
        Some(idx) => &model_id[idx + 1..],
        None => model_id,
    };
    let before_colon = after_slash.split(':').next().unwrap_or("");
    let mut normalized = before_colon.trim().replace('@', "-").to_ascii_lowercase();
    if let Some(stripped) = normalized.strip_suffix("[1m]") {
        normalized = stripped.trim().to_string();
    }
    normalized
}

/// Check whether a model ID refers to an OpenAI GPT model.
pub fn is_gpt_model_id(model_id: &str) -> bool {
    let norm = normalize_model_id(model_id);
    let bytes = norm.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if &bytes[i..i + 4] == b"gpt-" {
            if i == 0 || !bytes[i - 1].is_ascii_alphanumeric() {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Shorten token count (1000000 -> 1M, 262144 -> 256K, 200000 -> 200K).
pub fn format_token_count(tokens: u64) -> String {
    let base: f64 = if tokens % 1024 == 0 { 1024.0 } else { 1000.0 };
    let val = tokens as f64;
    if val >= base * base {
        format!("{}M", format_sig3(val / (base * base)))
    } else if val >= base {
        format!("{}K", format_sig3(val / base))
    } else {
        tokens.to_string()
    }
}

fn format_sig3(v: f64) -> String {
    if v >= 100.0 {
        format!("{:.0}", v)
    } else if v >= 10.0 {
        let s = format!("{:.1}", v);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        let s = format!("{:.2}", v);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn has_control_chars(s: &str) -> bool {
    s.chars().any(|c| (c as u32) < 0x20 || (c as u32) == 0x7f)
}

fn strip_control_chars(s: &str) -> String {
    s.chars()
        .filter(|c| !(((*c as u32) < 0x20) || (*c as u32) == 0x7f))
        .collect::<String>()
        .trim()
        .to_string()
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn valid_token_limit(value: Option<u64>) -> Option<u64> {
    value.filter(|&n| n > 0 && n <= RELAY_CONTEXT_WINDOW_MAX)
}

/// Filter, deduplicate, and canonically order effort levels.
pub fn clean_effort_levels(values: &[String]) -> Vec<String> {
    RELAY_EFFORT_LEVELS
        .iter()
        .filter(|level| values.iter().any(|v| v == **level))
        .map(|s| (*s).to_string())
        .collect()
}

/// Clean and deduplicate provider models while preserving input order.
pub fn clean_relay_models(models: &[RelayModel]) -> Vec<RelayModel> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in models {
        let id = strip_control_chars(&raw.id);
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        let cleaned_name = raw
            .name
            .as_deref()
            .map(|n| collapse_ws(&strip_control_chars(n)))
            .map(|n| n.chars().take(RELAY_MODEL_NAME_MAX).collect::<String>())
            .filter(|n| !n.is_empty() && n != &id);
        let efforts = raw
            .efforts
            .as_deref()
            .map(clean_effort_levels)
            .filter(|v| !v.is_empty());
        out.push(RelayModel {
            id,
            name: cleaned_name,
            context_window: valid_token_limit(raw.context_window),
            max_output_tokens: valid_token_limit(raw.max_output_tokens),
            images: raw.images,
            efforts,
        });
    }
    out
}

/// Compact effort level label (3+ consecutive levels collapse to `first → last`).
pub fn format_effort_levels(levels: &[String]) -> String {
    if levels.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    let mut previous: isize = -1;
    let mut start = 0usize;
    let append = |parts: &mut Vec<String>, start: &mut usize, end: usize| {
        if end - *start >= 3 {
            parts.push(format!("{} → {}", levels[*start], levels[end - 1]));
        } else {
            for item in &levels[*start..end] {
                parts.push(item.clone());
            }
        }
        *start = end;
    };
    for (index, level) in levels.iter().enumerate() {
        let Some(pos) = RELAY_EFFORT_LEVELS.iter().position(|c| *c == level.as_str()) else {
            return levels.join(", ");
        };
        let rank = pos as isize;
        if rank <= previous {
            return levels.join(", ");
        }
        if index > 0 && rank != previous + 1 {
            append(&mut parts, &mut start, index);
        }
        previous = rank;
    }
    append(&mut parts, &mut start, levels.len());
    parts.join(", ")
}

fn is_http_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(|h| !h.is_empty())
}

/// Normalize a relay provider base URL (strip query, fragment, trailing slashes, and endpoint suffixes).
pub fn normalize_base_url(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    if value.is_empty() {
        return Err("请填写请求地址".to_string());
    }
    if !is_http_url(value) {
        return Err("请求地址必须是有效的 http:// 或 https:// URL".to_string());
    }
    let mut url = Url::parse(value).map_err(|_| "请求地址必须是有效的 http:// 或 https:// URL".to_string())?;
    url.set_query(None);
    url.set_fragment(None);
    let mut pathname = url.path().trim_end_matches('/').to_string();
    let lower = pathname.to_ascii_lowercase();
    if let Some(suffix) = ENDPOINT_SUFFIXES.iter().find(|s| lower.ends_with(**s)) {
        pathname.truncate(pathname.len() - suffix.len());
        pathname = pathname.trim_end_matches('/').to_string();
    }
    if pathname.is_empty() {
        url.set_path("/");
    } else {
        url.set_path(&pathname);
    }
    Ok(url.to_string().trim_end_matches('/').to_string())
}

pub fn relay_latency_url(raw: &str) -> Result<String, String> {
    normalize_base_url(raw)
}

fn ends_with_version_segment(url: &str) -> bool {
    let Some(last) = url.rsplit('/').next() else {
        return false;
    };
    let mut chars = last.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first != 'v' && first != 'V' {
        return false;
    }
    let rest: String = chars.collect();
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

fn ends_with_v1(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.ends_with("/v1")
}

/// Convert provider base URL to `(anthropic_base_url, openai_base_url)`.
pub fn relay_endpoints(base_url: &str) -> (String, String) {
    let base = base_url.trim().trim_end_matches('/');
    if ends_with_v1(base) {
        (base[..base.len() - 3].to_string(), base.to_string())
    } else if ends_with_version_segment(base) {
        (base.to_string(), base.to_string())
    } else {
        (base.to_string(), format!("{base}/v1"))
    }
}

pub fn clean_protocols(picked: &[String]) -> Vec<String> {
    let list: Vec<String> = RELAY_PROTOCOLS
        .iter()
        .filter(|p| picked.iter().any(|v| v == **p))
        .map(|s| (*s).to_string())
        .collect();
    if list.is_empty() {
        RELAY_PROTOCOLS.iter().map(|s| (*s).to_string()).collect()
    } else {
        list
    }
}

fn clean_provider_input(input: RelayProviderInput) -> Result<RelayProvider, String> {
    let name = collapse_ws(input.name.trim());
    if name.is_empty() {
        return Err("请填写供应商名称".to_string());
    }
    let api_key = input.api_key.trim().to_string();
    if api_key.is_empty() {
        return Err("请填写 API Key".to_string());
    }
    if has_control_chars(&api_key) {
        return Err("API Key 包含非法控制字符".to_string());
    }
    let base_url = normalize_base_url(&input.base_url)?;
    let website_url = input
        .website_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(ref wu) = website_url {
        if !is_http_url(wu) {
            return Err("官网地址必须是有效的 http:// 或 https:// URL".to_string());
        }
    }
    let models = clean_relay_models(&input.models);
    let default_model = input
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(ref dm) = default_model {
        if !models.iter().any(|m| &m.id == dm) {
            return Err(format!("默认模型「{dm}」不在模型列表中"));
        }
    }
    let note = input
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok(RelayProvider {
        id: String::new(),
        name,
        note,
        website_url,
        api_key,
        base_url,
        protocols: clean_protocols(&input.protocols),
        models,
        default_model,
        created_at: 0,
        updated_at: 0,
    })
}

pub fn list_relay_state() -> RelayState {
    get_relay_state()
}

pub fn upsert_relay_provider(input: RelayProviderInput) -> Result<RelayState, String> {
    let existing_id = input
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut cleaned = clean_provider_input(input)?;
    let mut providers = get_relay_providers();
    let now = now_ms();

    if let Some(id) = existing_id {
        let Some(pos) = providers.iter().position(|p| p.id == id) else {
            return Err("未找到该供应商".to_string());
        };
        cleaned.id = id;
        cleaned.created_at = providers[pos].created_at;
        cleaned.updated_at = now;
        log(
            "info",
            &format!("[Relay] 已更新供应商 {}（{}）", cleaned.name, cleaned.base_url),
        );
        providers[pos] = cleaned;
        set_relay_providers(providers);
        return Ok(get_relay_state());
    }

    let id = Uuid::new_v4().to_string();
    cleaned.id = id.clone();
    cleaned.created_at = now;
    cleaned.updated_at = now;
    log(
        "info",
        &format!("[Relay] 已添加供应商 {}（{}）", cleaned.name, cleaned.base_url),
    );
    providers.push(cleaned);
    set_relay_providers(providers);
    if get_relay_state().current_id.is_none() && !get_relay_server_config().disabled {
        set_relay_current_id(Some(id));
    }
    Ok(get_relay_state())
}

pub fn delete_relay_provider(id: &str) -> Result<RelayState, String> {
    let state = get_relay_state();
    let Some(target) = state.providers.iter().find(|p| p.id == id) else {
        return Ok(state);
    };
    let name = target.name.clone();
    let remaining: Vec<RelayProvider> = state.providers.into_iter().filter(|p| p.id != id).collect();
    set_relay_providers(remaining);
    if state.current_id.as_deref() == Some(id) {
        set_relay_current_id(None);
    }
    log("info", &format!("[Relay] 已删除供应商 {name}"));
    Ok(get_relay_state())
}

pub fn reorder_relay_providers(ids: &[String]) -> RelayState {
    let providers = get_relay_providers();
    let unique: HashSet<&str> = ids.iter().map(String::as_str).collect();
    if ids.len() != providers.len() || unique.len() != ids.len() {
        log("warn", "[Relay] 重排供应商列表参数不合法");
        return get_relay_state();
    }
    let mut by_id = BTreeMap::new();
    for p in providers {
        by_id.insert(p.id.clone(), p);
    }
    let mut next = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(p) = by_id.remove(id) else {
            log("warn", "[Relay] 重排供应商时未找到对应 ID");
            return get_relay_state();
        };
        next.push(p);
    }
    set_relay_providers(next);
    get_relay_state()
}

pub fn select_relay_provider(id: Option<&str>) -> Result<RelayState, String> {
    let cleaned = id.map(str::trim).filter(|s| !s.is_empty());
    if let Some(pid) = cleaned {
        if get_relay_provider(pid).is_none() {
            return Err("未找到该供应商".to_string());
        }
        set_relay_current_id(Some(pid.to_string()));
    } else {
        set_relay_current_id(None);
    }
    Ok(get_relay_state())
}

// ============ Model Fetching ============

fn model_list_candidates(base_url: &str) -> Vec<String> {
    let base = base_url.trim().trim_end_matches('/');
    let mut out = Vec::new();
    let mut push_unique = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    if ends_with_version_segment(base) {
        push_unique(format!("{base}/models"));
        if !ends_with_v1(base) {
            push_unique(format!("{base}/v1/models"));
        }
    } else {
        push_unique(format!("{base}/v1/models"));
    }
    if let Some(suffix) = KNOWN_COMPAT_SUFFIXES.iter().find(|s| base.ends_with(**s)) {
        let root = base[..base.len() - suffix.len()].trim_end_matches('/');
        if is_http_url(root) {
            push_unique(format!("{root}/v1/models"));
            push_unique(format!("{root}/models"));
            if *suffix == "/apps/anthropic" {
                push_unique(format!("{root}/compatible-mode/v1/models"));
            }
        }
    }
    out
}

fn model_fetch_header_sets(api_key: &str, protocols: &[String]) -> Vec<Vec<(String, String)>> {
    let anthropic = protocols.iter().any(|p| p == "anthropic");
    let openai_style = protocols.iter().any(|p| p == "openai" || p == "responses");
    let mut sets = Vec::new();
    if !openai_style && anthropic {
        sets.push(vec![
            ("User-Agent".to_string(), RELAY_USER_AGENT.to_string()),
            ("Accept".to_string(), "application/json".to_string()),
            ("x-api-key".to_string(), api_key.to_string()),
            ("anthropic-version".to_string(), "2023-06-01".to_string()),
        ]);
        return sets;
    }
    sets.push(vec![
        ("User-Agent".to_string(), RELAY_USER_AGENT.to_string()),
        ("Accept".to_string(), "application/json".to_string()),
        ("Authorization".to_string(), format!("Bearer {api_key}")),
    ]);
    if anthropic {
        sets.push(vec![
            ("User-Agent".to_string(), RELAY_USER_AGENT.to_string()),
            ("Accept".to_string(), "application/json".to_string()),
            ("Authorization".to_string(), format!("Bearer {api_key}")),
            ("x-api-key".to_string(), api_key.to_string()),
            ("anthropic-version".to_string(), "2023-06-01".to_string()),
        ]);
    }
    sets
}

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn is_non_chat_model(entry: &serde_json::Map<String, Value>) -> bool {
    let Some(types) = entry.get("supported_endpoint_types").and_then(|v| v.as_array()) else {
        return false;
    };
    let Some(first) = types.first().and_then(|v| v.as_str()) else {
        return false;
    };
    NON_CHAT_ENDPOINT_TYPES.contains(&first)
}

fn parse_fetched_entry(entry: &serde_json::Map<String, Value>, id: String) -> RelayFetchedModel {
    let raw_name = non_empty_str(entry.get("name"));
    let name = non_empty_str(entry.get("display_name"))
        .or_else(|| non_empty_str(entry.get("displayName")))
        .or_else(|| non_empty_str(entry.get("modelName")))
        .or_else(|| raw_name.filter(|n| !n.starts_with("models/")));
    let owned_by = non_empty_str(entry.get("owned_by"));
    RelayFetchedModel { id, name, owned_by }
}

pub fn parse_model_list(body: &Value) -> Vec<RelayFetchedModel> {
    let mut entries = Vec::new();
    let data_arr = body
        .as_array()
        .or_else(|| body.get("data").and_then(|v| v.as_array()));
    if let Some(arr) = data_arr {
        for item in arr {
            let Some(obj) = item.as_object() else {
                continue;
            };
            if is_non_chat_model(obj) {
                continue;
            }
            let Some(id) = non_empty_str(obj.get("id")) else {
                continue;
            };
            entries.push(parse_fetched_entry(obj, id));
        }
    } else if let Some(models) = body.get("models").and_then(|v| v.as_array()) {
        for item in models {
            if let Some(s) = item.as_str() {
                let id = s.trim();
                if !id.is_empty() {
                    entries.push(RelayFetchedModel {
                        id: id.to_string(),
                        name: None,
                        owned_by: None,
                    });
                }
                continue;
            }
            let Some(obj) = item.as_object() else {
                continue;
            };
            let id = non_empty_str(obj.get("slug"))
                .or_else(|| non_empty_str(obj.get("id")))
                .or_else(|| {
                    non_empty_str(obj.get("name"))
                        .and_then(|n| n.strip_prefix("models/").map(str::to_string))
                });
            if let Some(id) = id {
                entries.push(parse_fetched_entry(obj, id));
            }
        }
    }

    let mut by_id = BTreeMap::new();
    for entry in entries {
        if !entry.id.is_empty() {
            by_id.entry(entry.id.clone()).or_insert(entry);
        }
    }
    by_id.into_values().collect()
}

fn error_body_snippet(body: &str, api_key: &str) -> String {
    let masked = if !api_key.is_empty() {
        body.replace(api_key, "***")
    } else {
        body.to_string()
    };
    let flat = collapse_ws(&masked);
    if flat.chars().count() > 300 {
        let mut s: String = flat.chars().take(300).collect();
        s.push('…');
        s
    } else {
        flat
    }
}

pub async fn fetch_relay_models(
    base_url: &str,
    api_key: &str,
    protocols: &[String],
) -> Result<RelayModelFetchResult, String> {
    let base = normalize_base_url(base_url)?;
    let key = api_key.trim();
    if key.is_empty() {
        return Err("请填写 API Key".to_string());
    }
    if has_control_chars(key) {
        return Err("API Key 包含非法控制字符".to_string());
    }
    let cleaned_protocols = clean_protocols(protocols);
    let candidates = model_list_candidates(&base);
    let header_sets = model_fetch_header_sets(key, &cleaned_protocols);
    let http = client();

    for url in &candidates {
        for (attempt, hdrs) in header_sets.iter().enumerate() {
            let mut req = http
                .get(url)
                .timeout(Duration::from_millis(FETCH_TIMEOUT_MS));
            for (k, v) in hdrs {
                req = req.header(k.as_str(), v.as_str());
            }
            let res = match req.send().await {
                Ok(r) => r,
                Err(e) => {
                    if e.is_timeout() {
                        return Err(format!("请求超时（{}秒）", FETCH_TIMEOUT_MS / 1000));
                    }
                    return Err(format!("获取模型列表失败：{e}"));
                }
            };
            let status = res.status().as_u16();
            let ok = res.status().is_success();
            let body = res.text().await.unwrap_or_default();
            if status == 404 || status == 405 {
                break;
            }
            if (status == 401 || status == 403) && attempt + 1 < header_sets.len() {
                continue;
            }
            if !ok {
                return Err(format!(
                    "获取模型列表失败（HTTP {status}）：{}",
                    error_body_snippet(&body, key)
                ));
            }
            let parsed: Value = serde_json::from_str(&body)
                .map_err(|_| "供应商返回的模型列表不是有效的 JSON".to_string())?;
            let models = parse_model_list(&parsed);
            log(
                "info",
                &format!("[Relay] 从 {url} 取到 {} 个模型", models.len()),
            );
            return Ok(RelayModelFetchResult {
                models,
                url: url.clone(),
            });
        }
    }

    Err(format!(
        "未能找到模型列表接口（已尝试：{}）",
        candidates.join(", ")
    ))
}

// ============ Latency Test ============

async fn drain_response(res: reqwest::Response) {
    let _ = tokio::time::timeout(Duration::from_secs(3), res.bytes()).await;
}

pub async fn test_relay_latency(base_url: &str, api_key: &str) -> RelayLatencyResult {
    let url = match relay_latency_url(base_url) {
        Ok(u) => u,
        Err(error) => {
            return RelayLatencyResult {
                url: base_url.trim().to_string(),
                ok: false,
                status: None,
                latency_ms: None,
                error: Some(error),
            }
        }
    };
    let timeout_msg = format!("请求超时（{}秒）", LATENCY_TIMEOUT_MS / 1000);
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(RELAY_USER_AGENT));
    headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
    let _ = api_key; // Do not leak key on bare root URL probe
    let http = client();

    // Warm up DNS/TCP/TLS connection first so the second request measures steady-state latency.
    match http
        .get(&url)
        .headers(headers.clone())
        .timeout(Duration::from_millis(LATENCY_TIMEOUT_MS))
        .send()
        .await
    {
        Ok(warm) => drain_response(warm).await,
        Err(e) if e.is_timeout() => {
            return RelayLatencyResult {
                url,
                ok: false,
                status: None,
                latency_ms: None,
                error: Some(timeout_msg),
            };
        }
        Err(_) => {}
    }

    let started = Instant::now();
    match http
        .get(&url)
        .headers(headers)
        .timeout(Duration::from_millis(LATENCY_TIMEOUT_MS))
        .send()
        .await
    {
        Ok(res) => {
            let latency_ms = started.elapsed().as_millis() as i64;
            let status = res.status().as_u16();
            drain_response(res).await;
            RelayLatencyResult {
                url,
                ok: true,
                status: Some(status),
                latency_ms: Some(latency_ms),
                error: None,
            }
        }
        Err(e) => {
            let msg = if e.is_timeout() {
                timeout_msg
            } else {
                e.to_string()
            };
            RelayLatencyResult {
                url,
                ok: false,
                status: None,
                latency_ms: None,
                error: Some(msg),
            }
        }
    }
}

#[allow(dead_code)]
fn _unused_auth_header_check() {
    let _ = AUTHORIZATION;
}
