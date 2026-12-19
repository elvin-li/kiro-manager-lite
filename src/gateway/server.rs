use crate::gateway::stats::{
    clear_rpm_windows, create_usage_collector, record_request, record_response, ChatStreamFormat,
    UsageCollector,
};
use crate::kiro::endpoints::{kiro_amz_user_agent, kiro_user_agent};
use crate::logging::log;
use crate::net::outbound_log::record_outbound;
use crate::net::{client, http_request};
use crate::types::{
    normalize_retry_statuses, parse_model_effort, BonusUsage, KeyModelInfo, QUOTA_EXHAUSTED_REASONS,
};
use crate::utils::{now_ms, truncate_chars};
use axum::body::{to_bytes, Body};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Router;
use bytes::Bytes;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap as ReqHeaderMap, HeaderName as ReqHeaderName, HeaderValue as ReqHeaderValue};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use url::Url;

const HEALTH_PATH: &str = "/__kiro_key_health";
const HEALTH_MARKER: &str = "kiro-manager-key-ok";
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_REQUEST_BODY_BYTES: usize = 256 * 1024 * 1024;

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "transfer-encoding",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "upgrade",
];

const PROFILE_ARN_HEADERS: &[&str] = &["x-amzn-kiro-profile-arn", "x-amzn-kiro-profile"];

fn runtime_base(region: &str) -> String {
    format!("https://runtime.{region}.kiro.dev")
}

fn management_base(region: &str) -> String {
    format!("https://management.{region}.kiro.dev")
}

fn mask_key(k: &str) -> String {
    if k.is_empty() {
        return "(empty)".to_string();
    }
    let chars: Vec<char> = k.chars().collect();
    if chars.len() <= 12 {
        let prefix: String = chars.iter().take(4).collect();
        return format!("{prefix}***");
    }
    let prefix: String = chars.iter().take(8).collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}…{suffix}")
}

// ---------------------------------------------------------------------------
// Auto-retry policy
// ---------------------------------------------------------------------------

const MIN_ATTEMPTS: u32 = 1;
const MAX_ATTEMPTS_LIMIT: u32 = 100;
const MIN_DELAY_MS: u64 = 0;
const MAX_DELAY_MS: u64 = 60_000;

#[derive(Debug, Clone)]
struct RetryPolicy {
    enabled: bool,
    statuses: HashSet<u16>,
    max_attempts: u32,
    delay_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            statuses: HashSet::new(),
            max_attempts: 10,
            delay_ms: 100,
        }
    }
}

static RETRY_POLICY: OnceLock<RwLock<RetryPolicy>> = OnceLock::new();

fn retry_policy_lock() -> &'static RwLock<RetryPolicy> {
    RETRY_POLICY.get_or_init(|| RwLock::new(RetryPolicy::default()))
}

/// Update the gateway auto-retry policy from runtime settings.
pub fn set_gateway_retry_policy(enabled: bool, statuses: &[u16], attempts: u32, delay_ms: u64) {
    let normalized = normalize_retry_statuses(statuses);
    let max_attempts = attempts.clamp(MIN_ATTEMPTS, MAX_ATTEMPTS_LIMIT);
    let clamped_delay = delay_ms.clamp(MIN_DELAY_MS, MAX_DELAY_MS);
    let mut g = retry_policy_lock().write().unwrap();
    g.enabled = enabled;
    g.statuses = normalized.into_iter().collect();
    g.max_attempts = max_attempts;
    g.delay_ms = clamped_delay;
}

fn retry_status_label(status: u16) -> String {
    match status {
        429 => "429 请求过于频繁".to_string(),
        500 => "500 服务端内部错误".to_string(),
        502 => "502 网关错误".to_string(),
        503 => "503 服务暂时不可用".to_string(),
        504 => "504 网关超时".to_string(),
        408 => "408 请求超时".to_string(),
        402 => "402 额度已用尽".to_string(),
        403 => "403 无权限 / 凭证失效".to_string(),
        409 => "409 资源冲突".to_string(),
        _ => status.to_string(),
    }
}

fn parse_structured_body(body: &[u8]) -> Option<Map<String, Value>> {
    if let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(body) {
        return Some(map);
    }
    if let Ok(Value::Object(map)) = ciborium::de::from_reader::<Value, _>(body) {
        return Some(map);
    }
    None
}

fn open_ai_error(parsed: &Map<String, Value>) -> Option<&Map<String, Value>> {
    parsed.get("error").and_then(|v| v.as_object())
}

fn describe_failure(body: &[u8]) -> String {
    if body.is_empty() {
        return String::new();
    }
    if let Some(parsed) = parse_structured_body(body) {
        let candidates: Vec<Option<&Value>> = if let Some(nested) = open_ai_error(&parsed) {
            vec![nested.get("message"), nested.get("code"), nested.get("type")]
        } else {
            vec![
                parsed.get("message"),
                parsed.get("reason"),
                parsed.get("__type"),
            ]
        };
        let parts: Vec<String> = candidates
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if !parts.is_empty() {
            return truncate_chars(&parts.join(" / "), 240);
        }
    }
    let text = String::from_utf8_lossy(body);
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, 240)
}

fn throttle_reason_of(body: &[u8]) -> Option<String> {
    let parsed = parse_structured_body(body)?;
    if let Some(reason) = parsed
        .get("reason")
        .or_else(|| parsed.get("Reason"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(reason.to_string());
    }
    let nested = open_ai_error(&parsed)?;
    for key in ["code", "type"] {
        if let Some(val) = nested
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let stripped = val.strip_prefix("kiro:").unwrap_or(val);
            return Some(stripped.to_uppercase());
        }
    }
    None
}

fn is_retryable_response(status: u16, reason: Option<&str>) -> bool {
    if let Some(r) = reason {
        if QUOTA_EXHAUSTED_REASONS.contains(&r) {
            return false;
        }
    }
    if status == 402 && reason.is_none() {
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// Path matching & profileArn scrubbing
// ---------------------------------------------------------------------------

fn is_responses_path(clean_path: &str) -> bool {
    clean_path.eq_ignore_ascii_case("/v1/responses")
        || clean_path.eq_ignore_ascii_case("/v1/responses/")
}

fn is_chat_path(clean_path: &str) -> bool {
    if is_responses_path(clean_path) {
        return true;
    }
    let lower = clean_path.to_ascii_lowercase();
    lower.contains("generateassistantresponse")
        || lower.contains("sendmessage")
        || lower.contains("converse")
}

/// Kiro 1.0.4xx 的对话改走 awsJson 1.0：路径固定为 POST /，操作名在 x-amz-target 请求头中
fn is_chat_target(amz_target: &str) -> bool {
    let Some(op) = amz_target.rsplit('.').next() else {
        return false;
    };
    if !amz_target.contains('.') {
        return false;
    }
    matches!(
        op.to_ascii_lowercase().as_str(),
        "generateassistantresponse" | "sendmessagestreaming" | "sendmessage" | "converse"
    )
}

fn is_chat_request(clean_path: &str, amz_target: &str) -> bool {
    is_chat_path(clean_path) || is_chat_target(amz_target)
}

fn bytes_contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn scrub_profile_arn(node: &mut Value) -> bool {
    match node {
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                if scrub_profile_arn(item) {
                    changed = true;
                }
            }
            changed
        }
        Value::Object(map) => {
            let mut changed = map.remove("profileArn").is_some();
            for val in map.values_mut() {
                if scrub_profile_arn(val) {
                    changed = true;
                }
            }
            changed
        }
        _ => false,
    }
}

fn strip_profile_arn_from_body(body: &[u8], content_type: Option<&str>) -> Vec<u8> {
    if body.is_empty() {
        return Vec::new();
    }
    let is_cbor = content_type
        .map(|ct| ct.to_ascii_lowercase().contains("cbor"))
        .unwrap_or(false);
    if is_cbor {
        if let Ok(mut val) = ciborium::de::from_reader::<Value, _>(body) {
            if scrub_profile_arn(&mut val) {
                let mut out = Vec::new();
                if ciborium::ser::into_writer(&val, &mut out).is_ok() {
                    return out;
                }
            }
        }
        return body.to_vec();
    }

    if !bytes_contains_subslice(body, b"profileArn") {
        return body.to_vec();
    }
    let Ok(mut val) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    if scrub_profile_arn(&mut val) {
        if let Ok(encoded) = serde_json::to_vec(&val) {
            return encoded;
        }
    }
    body.to_vec()
}

fn is_hop_by_hop(lower_name: &str) -> bool {
    HOP_BY_HOP.contains(&lower_name)
}

fn inject_auth_headers(
    incoming: &HeaderMap,
    target_host: &str,
    key: &str,
    body_len: usize,
) -> ReqHeaderMap {
    let mut headers = ReqHeaderMap::new();
    for (k, v) in incoming.iter() {
        let lk = k.as_str().to_ascii_lowercase();
        if lk == "host"
            || lk == "authorization"
            || lk == "content-length"
            || lk == "tokentype"
            || lk == "accept-encoding"
            || PROFILE_ARN_HEADERS.contains(&lk.as_str())
            || is_hop_by_hop(&lk)
        {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            ReqHeaderName::from_bytes(k.as_str().as_bytes()),
            ReqHeaderValue::from_bytes(v.as_bytes()),
        ) {
            headers.append(name, val);
        }
    }

    if let Ok(v) = ReqHeaderValue::from_str(target_host) {
        headers.insert(ReqHeaderName::from_static("host"), v);
    }
    if let Ok(v) = ReqHeaderValue::from_str(&format!("Bearer {key}")) {
        headers.insert(ReqHeaderName::from_static("authorization"), v);
    }
    headers.insert(
        ReqHeaderName::from_static("tokentype"),
        ReqHeaderValue::from_static("API_KEY"),
    );

    if body_len > 0 {
        if let Ok(v) = ReqHeaderValue::from_str(&body_len.to_string()) {
            headers.insert(ReqHeaderName::from_static("content-length"), v);
        }
    }

    if !headers.contains_key("x-amzn-kiro-agent-mode") {
        headers.insert(
            ReqHeaderName::from_static("x-amzn-kiro-agent-mode"),
            ReqHeaderValue::from_static("vibe"),
        );
    }

    let has_kiro_ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_ascii_lowercase().contains("kiroide"))
        .unwrap_or(false);
    if !has_kiro_ua {
        if let Ok(v) = ReqHeaderValue::from_str(&kiro_user_agent()) {
            headers.insert(ReqHeaderName::from_static("user-agent"), v);
        }
    }

    if !headers.contains_key("x-amz-user-agent") {
        if let Ok(v) = ReqHeaderValue::from_str(&kiro_amz_user_agent()) {
            headers.insert(ReqHeaderName::from_static("x-amz-user-agent"), v);
        }
    }

    if !headers.contains_key("x-amzn-codewhisperer-optout") {
        headers.insert(
            ReqHeaderName::from_static("x-amzn-codewhisperer-optout"),
            ReqHeaderValue::from_static("true"),
        );
    }

    headers
}

// ---------------------------------------------------------------------------
// Direct API calls (model list & usage limits)
// ---------------------------------------------------------------------------

async fn api_get(base: &str, url_path: &str, key: &str) -> Result<(u16, String), String> {
    let full = format!("{base}{url_path}");
    let target = Url::parse(&full).map_err(|e| e.to_string())?;
    let auth = format!("Bearer {key}");
    let ua = kiro_user_agent();
    let headers = [
        ("Accept", "application/json"),
        ("Authorization", auth.as_str()),
        ("tokentype", "API_KEY"),
        ("x-amzn-kiro-agent-mode", "vibe"),
        ("user-agent", ua.as_str()),
    ];
    let res = http_request(target.as_str(), "GET", &headers, None, Some(30_000)).await?;
    Ok((res.status, res.text()))
}

#[derive(Debug, Clone)]
pub struct FetchedModels {
    pub default_model: String,
    pub models: Vec<KeyModelInfo>,
}

pub async fn fetch_models(region: &str, key: &str) -> Result<FetchedModels, String> {
    let (status, body) = api_get(
        &management_base(region),
        "/List-Available-Models?origin=AI_EDITOR&maxResults=200",
        key,
    )
    .await?;
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}: {}", truncate_chars(&body, 200)));
    }
    let data: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let mut raw_models = data
        .get("models")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let default_model = data.get("defaultModel").cloned();
    let default_id = default_model
        .as_ref()
        .and_then(|m| m.get("modelId"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    if let Some(dm) = default_model {
        if !default_id.is_empty()
            && !raw_models
                .iter()
                .any(|m| m.get("modelId").and_then(|v| v.as_str()) == Some(default_id.as_str()))
        {
            raw_models.insert(0, dm);
        }
    }

    let models = raw_models
        .into_iter()
        .filter_map(|m| {
            let id = m.get("modelId")?.as_str()?.to_string();
            let name = m
                .get("modelName")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let rate = m.get("rateMultiplier").and_then(|v| v.as_f64());
            let effort = m
                .get("additionalModelRequestFieldsSchema")
                .and_then(parse_model_effort);
            Some(KeyModelInfo {
                id,
                name,
                rate,
                effort,
            })
        })
        .collect();

    Ok(FetchedModels {
        default_model: default_id,
        models,
    })
}

const USAGE_QUERY: &str = "origin=AI_EDITOR&resourceType=AGENTIC_REQUEST&isEmailRequired=true";

static KEY_USAGE_API_TYPE: OnceLock<RwLock<Option<String>>> = OnceLock::new();

fn key_usage_api_type_lock() -> &'static RwLock<Option<String>> {
    KEY_USAGE_API_TYPE.get_or_init(|| RwLock::new(None))
}

fn normalize_key_usage_api_type(kind: &str) -> &'static str {
    match kind {
        "rest" => "rest",
        "cbor" => "cbor",
        _ => "management",
    }
}

pub fn set_key_usage_api_type(kind: &str) {
    let val = normalize_key_usage_api_type(kind);
    *key_usage_api_type_lock().write().unwrap() = Some(val.to_string());
}

pub fn get_key_usage_api_type() -> String {
    if let Some(ref v) = *key_usage_api_type_lock().read().unwrap() {
        return v.clone();
    }
    normalize_key_usage_api_type(&crate::store::get_settings().key_usage_api_type).to_string()
}

fn is_fallback_usage_error(msg: &str) -> bool {
    ["HTTP 400", "HTTP 401", "HTTP 403"].iter().any(|prefix| {
        msg.strip_prefix(prefix)
            .map(|rest| rest.is_empty() || !rest.as_bytes()[0].is_ascii_digit())
            .unwrap_or(false)
    })
}

async fn get_usage_json(url: &str, headers: &[(&str, &str)]) -> Result<Value, String> {
    let res = http_request(url, "GET", headers, None, Some(30_000)).await?;
    let body = res.text();
    if !res.ok {
        return Err(format!("HTTP {}: {}", res.status, truncate_chars(&body, 200)));
    }
    serde_json::from_str(&body).map_err(|e| e.to_string())
}

async fn management_usage(region: &str, key: &str) -> Result<Value, String> {
    let url = format!("{}/Get-Usage-Limits?{USAGE_QUERY}", management_base(region));
    let auth = format!("Bearer {key}");
    let ua = kiro_user_agent();
    let headers = [
        ("Accept", "application/json"),
        ("Authorization", auth.as_str()),
        ("tokentype", "API_KEY"),
        ("x-amzn-kiro-agent-mode", "vibe"),
        ("user-agent", ua.as_str()),
    ];
    get_usage_json(&url, &headers).await
}

async fn rest_usage(region: &str, key: &str) -> Result<Value, String> {
    let url = format!("https://q.{region}.amazonaws.com/getUsageLimits?{USAGE_QUERY}");
    let auth = format!("Bearer {key}");
    let ua = kiro_user_agent();
    let amz_ua = kiro_amz_user_agent();
    let headers = [
        ("Accept", "application/json"),
        ("Authorization", auth.as_str()),
        ("tokentype", "API_KEY"),
        ("User-Agent", ua.as_str()),
        ("x-amz-user-agent", amz_ua.as_str()),
    ];
    get_usage_json(&url, &headers).await
}

async fn cbor_usage(key: &str) -> Result<Value, String> {
    let mut data = crate::kiro::api::get_api_key_portal_usage(key).await?;
    // 门户比 JSON 接口多一条 SANDBOX_RUNTIME（单位是秒），合计积分时会被一起累加，只留 CREDIT
    if let Some(list) = data
        .get_mut("usageBreakdownList")
        .and_then(|v| v.as_array_mut())
    {
        list.retain(|b| {
            let rt = b.get("resourceType").and_then(|v| v.as_str());
            rt.is_none() || rt == Some("CREDIT")
        });
    }
    Ok(data)
}

async fn fetch_usage_raw(region: &str, key: &str) -> Result<Value, String> {
    let api_type = get_key_usage_api_type();
    if api_type == "management" {
        return management_usage(region, key).await;
    }
    let res = if api_type == "rest" {
        rest_usage(region, key).await
    } else {
        cbor_usage(key).await
    };
    match res {
        Ok(data) => Ok(data),
        Err(msg) => {
            if !is_fallback_usage_error(&msg) {
                return Err(msg);
            }
            log(
                "warn",
                &format!(
                    "[KeyGateway] {} 用量接口失败（{}），改用管理接口：{}",
                    api_type.to_uppercase(),
                    truncate_chars(&msg, 120),
                    mask_key(key)
                ),
            );
            management_usage(region, key).await
        }
    }
}

fn pick_num(obj: Option<&Map<String, Value>>, keys: &[&str]) -> Option<f64> {
    let obj = obj?;
    for k in keys {
        let Some(v) = obj.get(*k) else {
            continue;
        };
        if let Some(n) = v.as_f64() {
            if !n.is_nan() {
                return Some(n);
            }
        }
        if let Some(s) = v.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                if let Ok(n) = trimmed.parse::<f64>() {
                    if !n.is_nan() {
                        return Some(n);
                    }
                }
            }
        }
    }
    None
}

fn collect_usage_pairs(node: &Value, out: &mut Vec<(Option<f64>, Option<f64>)>) {
    match node {
        Value::Array(items) => {
            for item in items {
                collect_usage_pairs(item, out);
            }
        }
        Value::Object(obj) => {
            let used = pick_num(
                Some(obj),
                &[
                    "currentUsageWithPrecision",
                    "currentUsage",
                    "usedCredits",
                    "used",
                ],
            );
            let limit = pick_num(
                Some(obj),
                &[
                    "usageLimitWithPrecision",
                    "usageLimit",
                    "totalCredits",
                    "limit",
                ],
            );
            if used.is_some() || limit.is_some() {
                out.push((used, limit));
            }
            for val in obj.values() {
                collect_usage_pairs(val, out);
            }
        }
        _ => {}
    }
}

fn tier_from_title(title: &str) -> String {
    let t = title.to_lowercase();
    if t.is_empty() {
        return String::new();
    }
    if t.contains("power") {
        return "power".to_string();
    }
    if t.contains("pro+") || t.contains("pro plus") || t.contains("promax") || t.contains("pro max")
    {
        return "pro+".to_string();
    }
    if t.contains("pro") {
        return "pro".to_string();
    }
    if t.contains("free") {
        return "free".to_string();
    }
    "other".to_string()
}

#[derive(Debug, Clone)]
pub struct AccountInfo {
    pub subscription_title: String,
    pub tier: String,
    pub used: Option<f64>,
    pub total: Option<f64>,
    pub base_used: Option<f64>,
    pub base_limit: Option<f64>,
    pub bonus_used: Option<f64>,
    pub bonus_limit: Option<f64>,
    pub bonuses: Vec<BonusUsage>,
    pub email: Option<String>,
    pub user_id: Option<String>,
    pub next_reset_at: Option<i64>,
}

fn parse_reset_at(value: Option<&Value>) -> Option<i64> {
    let val = value?;
    if let Some(n) = val.as_f64() {
        if n.is_finite() {
            return Some((n * 1000.0) as i64);
        }
    }
    if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
            return Some(dt.timestamp_millis());
        }
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f") {
            return Some(dt.and_utc().timestamp_millis());
        }
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
            return Some(dt.and_utc().timestamp_millis());
        }
        if let Ok(d) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
            return d.and_hms_opt(0, 0, 0).map(|dt| dt.and_utc().timestamp_millis());
        }
    }
    None
}

fn parse_expiry(value: Option<&Value>) -> Option<String> {
    let val = value?;
    if let Some(n) = val.as_f64() {
        if n.is_finite() {
            let ms = (n * 1000.0) as i64;
            return chrono::DateTime::from_timestamp_millis(ms)
                .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        }
    }
    val.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

struct Breakdown {
    base_used: Option<f64>,
    base_limit: Option<f64>,
    bonus_used: Option<f64>,
    bonus_limit: Option<f64>,
    bonuses: Vec<BonusUsage>,
}

fn extract_breakdown(data: &Value) -> Breakdown {
    let list = data
        .get("usageBreakdownList")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let credit = list
        .iter()
        .find(|b| {
            b.get("resourceType")
                .or_else(|| b.get("type"))
                .and_then(|v| v.as_str())
                == Some("CREDIT")
                || b.get("displayName").and_then(|v| v.as_str()) == Some("Credits")
        })
        .or_else(|| list.first());

    let credit_obj = credit.and_then(|v| v.as_object());
    let base_limit = pick_num(credit_obj, &["usageLimitWithPrecision", "usageLimit"]);
    let base_used = pick_num(credit_obj, &["currentUsageWithPrecision", "currentUsage"]);

    let mut bonus_used: Option<f64> = None;
    let mut bonus_limit: Option<f64> = None;
    let mut bonuses = Vec::new();

    if let Some(raw_bonuses) = credit
        .and_then(|c| c.get("bonuses"))
        .and_then(|v| v.as_array())
    {
        for b in raw_bonuses {
            let Some(b_obj) = b.as_object() else {
                continue;
            };
            let bonus_status = b_obj
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_uppercase();
            if matches!(
                bonus_status.as_str(),
                "EXPIRED" | "REVOKED" | "CANCELLED" | "CANCELED"
            ) {
                continue;
            }
            let u = pick_num(Some(b_obj), &["currentUsageWithPrecision", "currentUsage"]);
            let l = pick_num(Some(b_obj), &["usageLimitWithPrecision", "usageLimit"]);
            if let Some(uv) = u {
                bonus_used = Some(bonus_used.unwrap_or(0.0) + uv);
            }
            if let Some(lv) = l {
                bonus_limit = Some(bonus_limit.unwrap_or(0.0) + lv);
            }
            bonuses.push(BonusUsage {
                code: b_obj
                    .get("bonusCode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                name: b_obj
                    .get("displayName")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                bonus_type: b_obj
                    .get("bonusType")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                description: b_obj
                    .get("description")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                current: u.unwrap_or(0.0),
                limit: l.unwrap_or(0.0),
                expires_at: parse_expiry(b_obj.get("expiresAt")),
                extra: Map::new(),
            });
        }
    }

    Breakdown {
        base_used,
        base_limit,
        bonus_used,
        bonus_limit,
        bonuses,
    }
}

pub async fn fetch_account_info(region: &str, key: &str) -> Result<AccountInfo, String> {
    let data = fetch_usage_raw(region, key).await?;
    let sub = data.get("subscriptionInfo").and_then(|v| v.as_object());
    let title = sub
        .and_then(|s| s.get("subscriptionTitle").or_else(|| s.get("subscriptionType")))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let user = data.get("userInfo").and_then(|v| v.as_object());
    let email = user
        .and_then(|u| u.get("email"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let user_id = user
        .and_then(|u| u.get("userId"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut pairs = Vec::new();
    collect_usage_pairs(&data, &mut pairs);
    let mut used: Option<f64> = None;
    let mut total: Option<f64> = None;
    for (u, l) in pairs {
        if let Some(uv) = u {
            used = Some(used.unwrap_or(0.0) + uv);
        }
        if let Some(lv) = l {
            total = Some(total.unwrap_or(0.0) + lv);
        }
    }

    let breakdown = extract_breakdown(&data);
    Ok(AccountInfo {
        subscription_title: title.clone(),
        tier: tier_from_title(&title),
        used,
        total,
        base_used: breakdown.base_used,
        base_limit: breakdown.base_limit,
        bonus_used: breakdown.bonus_used,
        bonus_limit: breakdown.bonus_limit,
        bonuses: breakdown.bonuses,
        email,
        user_id,
        next_reset_at: parse_reset_at(data.get("nextDateReset")),
    })
}

// ---------------------------------------------------------------------------
// Observation state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct KeyCredential {
    pub id: String,
    pub key: String,
}

pub type KeyProvider = Arc<dyn Fn() -> Option<KeyCredential> + Send + Sync>;
pub type RegionProvider = Arc<dyn Fn() -> String + Send + Sync>;

#[derive(Debug, Clone, Default)]
pub struct KeyGatewayObservation {
    pub last_forwarded_key_id: Option<String>,
    pub last_forwarded_at: Option<i64>,
}

pub type ObservationCallback = Arc<dyn Fn(KeyGatewayObservation) + Send + Sync>;

#[derive(Default)]
struct ObservationRuntime {
    observation: KeyGatewayObservation,
    callback: Option<ObservationCallback>,
}

static OBS: OnceLock<Mutex<ObservationRuntime>> = OnceLock::new();

fn obs_lock() -> &'static Mutex<ObservationRuntime> {
    OBS.get_or_init(|| Mutex::new(ObservationRuntime::default()))
}

fn clear_observation() {
    let mut g = obs_lock().lock().unwrap();
    g.observation = KeyGatewayObservation::default();
}

fn record_forwarded(credential: &KeyCredential) {
    let (changed, snapshot, cb) = {
        let mut g = obs_lock().lock().unwrap();
        let key_changed = g.observation.last_forwarded_key_id.as_deref() != Some(&credential.id);
        g.observation = KeyGatewayObservation {
            last_forwarded_key_id: Some(credential.id.clone()),
            last_forwarded_at: Some(now_ms()),
        };
        (key_changed, g.observation.clone(), g.callback.clone())
    };
    if changed {
        if let Some(callback) = cb {
            callback(snapshot);
        }
    }
}

pub fn get_gateway_observation() -> KeyGatewayObservation {
    obs_lock().lock().unwrap().observation.clone()
}

// ---------------------------------------------------------------------------
// HTTP Proxy handlers (axum HTTP/1.1)
// ---------------------------------------------------------------------------

struct CancelOnDrop(Option<CancellationToken>);

impl CancelOnDrop {
    fn new(token: CancellationToken) -> Self {
        Self(Some(token))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(tok) = self.0.take() {
            tok.cancel();
        }
    }
}

#[derive(Clone)]
struct ProxyState {
    label: &'static str,
    cps_mode: bool,
    get_credential: KeyProvider,
    get_region: RegionProvider,
    shutdown: CancellationToken,
}

fn json_message_response(status: StatusCode, message: &str) -> Response {
    let body = serde_json::json!({ "message": message }).to_string();
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn copy_upstream_headers(up_headers: &ReqHeaderMap, drop_content_length: bool) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (k, v) in up_headers.iter() {
        let lk = k.as_str().to_ascii_lowercase();
        if is_hop_by_hop(&lk) {
            continue;
        }
        if drop_content_length && lk == "content-length" {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_str().as_bytes()),
            HeaderValue::from_bytes(v.as_bytes()),
        ) {
            out.append(name, val);
        }
    }
    out
}

fn preflight(uri: &Uri, get_credential: &KeyProvider) -> Result<KeyCredential, Response> {
    if uri.path() == HEALTH_PATH {
        let resp = Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/plain")
            .body(Body::from(HEALTH_MARKER))
            .unwrap_or_else(|_| StatusCode::OK.into_response());
        return Err(resp);
    }
    match get_credential() {
        Some(cred) => Ok(cred),
        None => Err(json_message_response(
            StatusCode::UNAUTHORIZED,
            "Key 网关：未配置 API Key",
        )),
    }
}

async fn handle_proxy(
    State(state): State<ProxyState>,
    method: Method,
    uri: Uri,
    incoming_headers: HeaderMap,
    body: Body,
) -> Response {
    let credential = match preflight(&uri, &state.get_credential) {
        Ok(c) => c,
        Err(resp) => return resp,
    };

    if state.cps_mode {
        let clean = uri.path();
        let amz_target = incoming_headers
            .get("x-amz-target")
            .or_else(|| incoming_headers.get("x-amzn-target"))
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let norm = |s: &str| -> String {
            s.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_lowercase())
                .collect()
        };
        let key = format!("{}|{}", norm(clean), norm(amz_target));
        let is_models = key.contains("availablemodels");
        let is_usage = key.contains("usagelimit");

        if is_models || is_usage {
            let content_type = if !amz_target.is_empty() {
                "application/x-amz-json-1.0"
            } else {
                "application/json"
            };
            let up_path = if is_models {
                "/List-Available-Models?origin=AI_EDITOR&maxResults=200"
            } else {
                "/Get-Usage-Limits?origin=AI_EDITOR&resourceType=AGENTIC_REQUEST"
            };
            let op_label = if is_models {
                "ListAvailableModels"
            } else {
                "GetUsageLimits"
            };
            let region = (state.get_region)();
            record_forwarded(&credential);
            return match api_get(&management_base(&region), up_path, &credential.key).await {
                Ok((status, resp_body)) => {
                    log(
                        "info",
                        &format!("[KeyGateway] <- [CPS] {op_label} HTTP {status}"),
                    );
                    let out_status = if (200..300).contains(&status) {
                        StatusCode::OK
                    } else {
                        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY)
                    };
                    Response::builder()
                        .status(out_status)
                        .header("content-type", content_type)
                        .body(Body::from(resp_body))
                        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
                }
                Err(e) => {
                    log(
                        "warn",
                        &format!("[KeyGateway] !! [CPS] {op_label} failed: {e}"),
                    );
                    let fallback = if is_models {
                        r#"{"models":[]}"#
                    } else {
                        "{}"
                    };
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", content_type)
                        .body(Body::from(fallback))
                        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
                }
            };
        }
    }

    let base_fn = if state.cps_mode {
        management_base
    } else {
        runtime_base
    };
    forward_generic(state, method, uri, incoming_headers, body, credential, base_fn).await
}

async fn forward_generic(
    state: ProxyState,
    method: Method,
    uri: Uri,
    incoming_headers: HeaderMap,
    body: Body,
    credential: KeyCredential,
    base_fn: fn(&str) -> String,
) -> Response {
    let raw_body = match to_bytes(body, MAX_REQUEST_BODY_BYTES).await {
        Ok(b) => b,
        Err(e) => {
            return json_message_response(
                StatusCode::BAD_REQUEST,
                &format!("bad request body: {e}"),
            );
        }
    };

    let req_content_type = incoming_headers
        .get("content-type")
        .and_then(|v| v.to_str().ok());
    let body_buf = strip_profile_arn_from_body(&raw_body, req_content_type);

    let region = (state.get_region)();
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    let target_url = format!("{}{}", base_fn(&region), path_and_query);
    let target = match Url::parse(&target_url) {
        Ok(u) => u,
        Err(e) => {
            return json_message_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("bad target url: {e}"),
            );
        }
    };
    let target_host = match target.port() {
        Some(p) => format!("{}:{p}", target.host_str().unwrap_or("")),
        None => target.host_str().unwrap_or("").to_string(),
    };

    let req_headers = inject_auth_headers(&incoming_headers, &target_host, &credential.key, body_buf.len());
    let key_tag = format!("key ({})", mask_key(&credential.key));
    let clean_path = uri.path().to_string();
    let amz_target = incoming_headers
        .get("x-amz-target")
        .or_else(|| incoming_headers.get("x-amzn-target"))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let chat = is_chat_request(&clean_path, &amz_target);
    let op_label = if clean_path == "/" && !amz_target.is_empty() {
        format!("{clean_path} {amz_target}")
    } else {
        clean_path.clone()
    };
    let label = state.label;

    let cancel = state.shutdown.child_token();
    let mut cancel_guard = CancelOnDrop::new(cancel.clone());

    let req_method = match reqwest::Method::from_bytes(method.as_str().as_bytes()) {
        Ok(m) => m,
        Err(e) => {
            cancel_guard.disarm();
            return json_message_response(
                StatusCode::BAD_REQUEST,
                &format!("bad method: {e}"),
            );
        }
    };

    let mut n: u32 = 1;
    loop {
        if cancel.is_cancelled() {
            cancel_guard.disarm();
            return StatusCode::BAD_GATEWAY.into_response();
        }

        let started_at = now_ms();
        let attempt_suffix = if n > 1 {
            format!(" (第 {n} 次尝试)")
        } else {
            String::new()
        };
        log(
            "info",
            &format!(
                "[KeyGateway] -> [{label}] {key_tag} {} {op_label} region={region}{attempt_suffix}",
                method.as_str()
            ),
        );

        record_forwarded(&credential);
        record_request(&credential.id, chat);
        record_outbound(target.as_str());

        let mut req = client()
            .request(req_method.clone(), target.as_str())
            .headers(req_headers.clone());
        if !body_buf.is_empty() {
            req = req.body(body_buf.clone());
        }

        let send_res = tokio::select! {
            _ = cancel.cancelled() => {
                cancel_guard.disarm();
                return StatusCode::BAD_GATEWAY.into_response();
            }
            res = tokio::time::timeout(UPSTREAM_TIMEOUT, req.send()) => res,
        };

        let up_res = match send_res {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                log("error", &format!("[KeyGateway] !! [{label}] upstream error: {e}"));
                record_response(&credential.id, 0, chat, Some(started_at));
                cancel_guard.disarm();
                return json_message_response(
                    StatusCode::BAD_GATEWAY,
                    &format!("upstream error: {e}"),
                );
            }
            Err(_) => {
                log(
                    "error",
                    &format!("[KeyGateway] !! [{label}] upstream error: upstream timeout"),
                );
                record_response(&credential.id, 0, chat, Some(started_at));
                cancel_guard.disarm();
                return json_message_response(
                    StatusCode::BAD_GATEWAY,
                    "upstream error: upstream timeout",
                );
            }
        };

        let status = up_res.status().as_u16();
        let ok_status = (200..300).contains(&status);

        if !ok_status {
            let up_headers = up_res.headers().clone();
            let body_res = tokio::select! {
                _ = cancel.cancelled() => {
                    cancel_guard.disarm();
                    return StatusCode::BAD_GATEWAY.into_response();
                }
                b = tokio::time::timeout(UPSTREAM_TIMEOUT, up_res.bytes()) => b,
            };

            let err_body = match body_res {
                Ok(Ok(b)) => b,
                _ => {
                    record_response(&credential.id, status, chat, Some(started_at));
                    cancel_guard.disarm();
                    let pass_headers = copy_upstream_headers(&up_headers, false);
                    let mut resp = Response::new(Body::empty());
                    *resp.status_mut() =
                        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
                    *resp.headers_mut() = pass_headers;
                    return resp;
                }
            };

            let reason = throttle_reason_of(&err_body);
            let detail = describe_failure(&err_body);
            let reason_tag = reason
                .as_deref()
                .map(|r| format!("（{r}）"))
                .unwrap_or_default();
            let tag = format!("{}{}", retry_status_label(status), reason_tag);
            let detail_part = if detail.is_empty() {
                String::new()
            } else {
                format!(" — {detail}")
            };

            let policy = retry_policy_lock().read().unwrap().clone();
            let may_retry = chat && policy.enabled && policy.statuses.contains(&status);
            if may_retry && is_retryable_response(status, reason.as_deref()) && n < policy.max_attempts
            {
                log(
                    "warn",
                    &format!(
                        "[KeyGateway] <- [{label}] {key_tag} {op_label} {tag}，{}ms 后重试（{n}/{}）{detail_part}",
                        policy.delay_ms, policy.max_attempts
                    ),
                );
                record_response(&credential.id, status, chat, Some(started_at));
                tokio::select! {
                    _ = cancel.cancelled() => {
                        cancel_guard.disarm();
                        return StatusCode::BAD_GATEWAY.into_response();
                    }
                    _ = tokio::time::sleep(Duration::from_millis(policy.delay_ms)) => {}
                }
                n += 1;
                continue;
            }

            let retried_part = if may_retry && n > 1 {
                format!("，已重试 {} 次仍失败", n - 1)
            } else {
                String::new()
            };
            log(
                "warn",
                &format!(
                    "[KeyGateway] <- [{label}] {key_tag} {op_label} {tag}{retried_part}{detail_part}"
                ),
            );
            record_response(&credential.id, status, chat, Some(started_at));
            cancel_guard.disarm();

            let mut pass_headers = copy_upstream_headers(&up_headers, true);
            if !err_body.is_empty() {
                if let Ok(val) = HeaderValue::from_str(&err_body.len().to_string()) {
                    pass_headers.insert(HeaderName::from_static("content-length"), val);
                }
            }
            let mut resp = Response::new(Body::from(err_body));
            *resp.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            *resp.headers_mut() = pass_headers;
            return resp;
        }

        // 2xx streaming response
        log("info", &format!("[KeyGateway] <- [{label}] {key_tag} HTTP {status}"));
        record_response(&credential.id, status, chat, Some(started_at));

        let up_headers = up_res.headers().clone();
        let encoding = up_headers
            .get("content-encoding")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let pass_headers = copy_upstream_headers(&up_headers, false);

        let collector = if chat {
            let format = if is_responses_path(&clean_path) {
                ChatStreamFormat::Sse
            } else {
                ChatStreamFormat::EventStream
            };
            let mut c = create_usage_collector(&credential.id, label, Some(started_at), format);
            c.note_encoding(&encoding);
            Some(c)
        } else {
            None
        };

        struct StreamState {
            upstream: std::pin::Pin<Box<dyn futures_util::Stream<Item = reqwest::Result<Bytes>> + Send>>,
            collector: Option<UsageCollector>,
            cancel: CancellationToken,
            guard: CancelOnDrop,
            done: bool,
        }

        let init = StreamState {
            upstream: Box::pin(up_res.bytes_stream()),
            collector,
            cancel: cancel.clone(),
            guard: cancel_guard,
            done: false,
        };

        let out_stream = futures_util::stream::unfold(init, |mut st| async move {
            if st.done {
                return None;
            }
            let next = tokio::select! {
                _ = st.cancel.cancelled() => {
                    st.done = true;
                    st.guard.disarm();
                    return None;
                }
                chunk = tokio::time::timeout(UPSTREAM_TIMEOUT, st.upstream.next()) => chunk,
            };

            match next {
                Ok(Some(Ok(bytes))) => {
                    if let Some(ref mut c) = st.collector {
                        c.feed(&bytes);
                    }
                    Some((Ok::<Bytes, std::io::Error>(bytes), st))
                }
                Ok(Some(Err(e))) => {
                    st.done = true;
                    if let Some(ref mut c) = st.collector {
                        c.finish();
                    }
                    st.guard.disarm();
                    Some((Err(std::io::Error::other(e.to_string())), st))
                }
                Ok(None) => {
                    st.done = true;
                    if let Some(ref mut c) = st.collector {
                        c.finish();
                    }
                    st.guard.disarm();
                    None
                }
                Err(_) => {
                    st.done = true;
                    if let Some(ref mut c) = st.collector {
                        c.finish();
                    }
                    st.guard.disarm();
                    Some((Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "upstream timeout")), st))
                }
            }
        });

        let mut resp = Response::new(Body::from_stream(out_stream));
        *resp.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
        *resp.headers_mut() = pass_headers;
        return resp;
    }
}

// ---------------------------------------------------------------------------
// Server lifecycle (KRS + CPS)
// ---------------------------------------------------------------------------

struct RunningProxy {
    port: u16,
    label: &'static str,
    shutdown: CancellationToken,
    task: JoinHandle<()>,
}

impl RunningProxy {
    async fn start(
        port: u16,
        label: &'static str,
        cps_mode: bool,
        get_credential: KeyProvider,
        get_region: RegionProvider,
    ) -> Result<Self, String> {
        let addr = format!("127.0.0.1:{port}");
        let listener = TcpListener::bind(&addr).await.map_err(|err| {
            let detail = if err.kind() == std::io::ErrorKind::AddrInUse {
                format!("端口 {port} 已被其它程序或本地网关占用")
            } else {
                format!("{label} 监听失败：{err}")
            };
            log("error", &format!("[KeyGateway] {detail}"));
            detail
        })?;

        let shutdown = CancellationToken::new();
        let state = ProxyState {
            label,
            cps_mode,
            get_credential,
            get_region,
            shutdown: shutdown.clone(),
        };
        let app = Router::new().fallback(handle_proxy).with_state(state);

        let token = shutdown.clone();
        let task = tokio::spawn(async move {
            let server = axum::serve(listener, app).with_graceful_shutdown(async move {
                token.cancelled().await;
            });
            if let Err(err) = server.await {
                log("error", &format!("[KeyGateway] [{label}] {err}"));
            }
        });

        log(
            "info",
            &format!("[KeyGateway] [{label}] listening on 127.0.0.1:{port}"),
        );
        Ok(Self {
            port,
            label,
            shutdown,
            task,
        })
    }

    fn is_running(&self) -> bool {
        !self.shutdown.is_cancelled() && !self.task.is_finished()
    }

    fn stop(self) {
        self.shutdown.cancel();
        self.task.abort();
        log("info", &format!("[KeyGateway] [{}] stopped", self.label));
    }
}

#[derive(Default)]
struct GatewayServers {
    krs: Option<RunningProxy>,
    cps: Option<RunningProxy>,
}

static SERVERS: OnceLock<Mutex<GatewayServers>> = OnceLock::new();
static START_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn servers_lock() -> &'static Mutex<GatewayServers> {
    SERVERS.get_or_init(|| Mutex::new(GatewayServers::default()))
}

fn start_mutex() -> &'static tokio::sync::Mutex<()> {
    START_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Bind both KRS and CPS local HTTP/1.1 servers before settings.json is modified.
/// If either fails to bind, the other is shut down cleanly.
pub async fn start_gateway(
    krs_port: u16,
    cps_port: u16,
    get_credential: KeyProvider,
    get_region: RegionProvider,
    on_observation_changed: Option<ObservationCallback>,
) -> Result<(), String> {
    if krs_port == cps_port {
        return Err("KRS 与 CPS 端口不能相同".to_string());
    }
    let _guard = start_mutex().lock().await;

    {
        let g = servers_lock().lock().unwrap();
        let same_ports = g.krs.as_ref().map(|s| s.port == krs_port && s.is_running()).unwrap_or(false)
            && g.cps.as_ref().map(|s| s.port == cps_port && s.is_running()).unwrap_or(false);
        if same_ports {
            return Ok(());
        }
    }

    stop_gateway();
    clear_observation();
    obs_lock().lock().unwrap().callback = on_observation_changed;

    let krs = RunningProxy::start(
        krs_port,
        "KRS",
        false,
        get_credential.clone(),
        get_region.clone(),
    )
    .await?;

    let cps = match RunningProxy::start(cps_port, "CPS", true, get_credential, get_region).await {
        Ok(s) => s,
        Err(e) => {
            krs.stop();
            clear_observation();
            obs_lock().lock().unwrap().callback = None;
            clear_rpm_windows();
            return Err(e);
        }
    };

    let mut g = servers_lock().lock().unwrap();
    g.krs = Some(krs);
    g.cps = Some(cps);
    Ok(())
}

pub fn stop_gateway() {
    let (krs, cps) = {
        let mut g = servers_lock().lock().unwrap();
        (g.krs.take(), g.cps.take())
    };
    if let Some(s) = krs {
        s.stop();
    }
    if let Some(s) = cps {
        s.stop();
    }
    clear_observation();
    obs_lock().lock().unwrap().callback = None;
    clear_rpm_windows();
}

pub fn gateway_running() -> bool {
    let g = servers_lock().lock().unwrap();
    g.krs.as_ref().map(|s| s.is_running()).unwrap_or(false)
        && g.cps.as_ref().map(|s| s.is_running()).unwrap_or(false)
}
