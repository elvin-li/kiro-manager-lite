use crate::kiro::api::list_available_profiles;
use crate::kiro::auth::{
    is_social_login, KIRO_BUILDER_ID_PLACEHOLDER_ARN, KIRO_SOCIAL_PROFILE_ARN,
};
use crate::kiro::endpoints::{
    aws_invocation_id, code_whisperer_endpoint, kiro_amz_user_agent, kiro_user_agent, q_endpoint,
    AWS_SINGLE_ATTEMPT_HEADERS,
};
use crate::net::event_stream::{json_of, take_frames, EventFrame};
use crate::net::{http_request, http_stream};
use crate::types::{
    parse_model_effort, ChatRawAttempt, ChatRawFrame, ChatRawTrace, ChatTestInput, ChatTestResult,
    KiroModelInfo,
};
use crate::utils::{now_ms, truncate_chars};
use futures_util::StreamExt;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use tokio_util::sync::CancellationToken;
use url::Url;

const AUTO_MODEL_ID: &str = "auto";
const PROFILE_ARN_TTL_MS: i64 = 10 * 60 * 1000;
const RAW_MAX_FRAMES: usize = 4000;
const RAW_MAX_BYTES: usize = 3 * 1024 * 1024;
const RAW_MAX_BODY: usize = 20 * 1024;
const STREAM_CONNECT_TIMEOUT_MS: u64 = 30_000;

#[derive(Clone)]
struct ProfileArnCacheEntry {
    arn: Option<String>,
    at: i64,
}

static PROFILE_ARN_CACHE: OnceLock<Mutex<HashMap<String, ProfileArnCacheEntry>>> = OnceLock::new();

fn profile_arn_cache() -> &'static Mutex<HashMap<String, ProfileArnCacheEntry>> {
    PROFILE_ARN_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn chat_endpoints() -> [String; 2] {
    [
        format!("{}/generateAssistantResponse", q_endpoint(None)),
        format!("{}/generateAssistantResponse", code_whisperer_endpoint(None)),
    ]
}

pub fn auth_headers(access_token: &str) -> Vec<(String, String)> {
    let mut out = vec![
        ("content-type".to_string(), "application/json".to_string()),
        ("Authorization".to_string(), format!("Bearer {access_token}")),
        ("user-agent".to_string(), kiro_user_agent()),
        ("x-amz-user-agent".to_string(), kiro_amz_user_agent()),
        ("x-amzn-kiro-agent-mode".to_string(), "vibe".to_string()),
        ("amz-sdk-invocation-id".to_string(), aws_invocation_id()),
    ];
    for (k, v) in AWS_SINGLE_ATTEMPT_HEADERS {
        out.push(((*k).to_string(), (*v).to_string()));
    }
    out
}

pub fn api_key_headers(api_key: &str) -> Vec<(String, String)> {
    let mut out = auth_headers(api_key);
    out.push(("tokentype".to_string(), "API_KEY".to_string()));
    out.push(("x-amzn-codewhisperer-optout".to_string(), "true".to_string()));
    out
}

pub fn api_key_chat_endpoint(region: &str) -> String {
    format!("https://runtime.{region}.kiro.dev/generateAssistantResponse")
}

fn normalize_model_id(model_id: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^((?i)claude-(?:sonnet|haiku|opus))-(\d+)-(\d{1,2})([^\d].*)?$").unwrap()
    });
    let trimmed = model_id.trim();
    re.replace(trimmed, "${1}-${2}.${3}${4}").into_owned()
}

fn token_key(access_token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(access_token.as_bytes());
    let full = hex::encode(hasher.finalize());
    full.chars().take(16).collect()
}

fn cached_profile_arn(key: &str) -> Option<ProfileArnCacheEntry> {
    let mut g = profile_arn_cache().lock().unwrap();
    let entry = g.get(key)?.clone();
    if now_ms() - entry.at < PROFILE_ARN_TTL_MS {
        Some(entry)
    } else {
        g.remove(key);
        None
    }
}

fn cache_profile_arn(key: String, arn: Option<String>) {
    let now = now_ms();
    let mut g = profile_arn_cache().lock().unwrap();
    g.retain(|_, v| now - v.at < PROFILE_ARN_TTL_MS);
    g.insert(key, ProfileArnCacheEntry { arn, at: now });
}

fn push_unique(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

pub async fn arn_candidates_for(
    access_token: &str,
    profile_arn: Option<&str>,
    region: Option<&str>,
    idp: Option<&str>,
    auth_method: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arn) = profile_arn.filter(|s| !s.is_empty()) {
        push_unique(&mut out, arn.to_string());
    }

    if is_social_login(auth_method, idp) {
        push_unique(&mut out, KIRO_SOCIAL_PROFILE_ARN.to_string());
    } else {
        let key = token_key(access_token);
        if let Some(cached) = cached_profile_arn(&key) {
            if let Some(arn) = cached.arn.filter(|s| !s.is_empty()) {
                push_unique(&mut out, arn);
            }
        } else {
            let arns = list_available_profiles(access_token, region).await;
            let first = arns.into_iter().next();
            cache_profile_arn(key, first.clone());
            if let Some(arn) = first.filter(|s| !s.is_empty()) {
                push_unique(&mut out, arn);
            }
        }
        if out.is_empty() || idp == Some("BuilderId") {
            push_unique(&mut out, KIRO_BUILDER_ID_PLACEHOLDER_ARN.to_string());
        }
    }
    out
}

fn is_auth_status(status: u16) -> bool {
    status == 400 || status == 401 || status == 403
}

fn is_terminal_status(status: u16) -> bool {
    status == 402 || status == 423
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RawTokenLimits {
    max_input_tokens: Option<u64>,
    max_output_tokens: Option<u64>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RawPromptCaching {
    supports_prompt_caching: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RawModel {
    model_id: Option<String>,
    model_name: Option<String>,
    description: Option<String>,
    rate_multiplier: Option<f64>,
    additional_model_request_fields_schema: Option<Value>,
    token_limits: Option<RawTokenLimits>,
    supported_input_types: Option<Vec<String>>,
    rate_unit: Option<String>,
    prompt_caching: Option<RawPromptCaching>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawModelsPage {
    default_model: Option<RawModel>,
    models: Option<Vec<RawModel>>,
    next_token: Option<String>,
}

fn to_model_info(m: RawModel, model_id: String) -> KiroModelInfo {
    let effort = m
        .additional_model_request_fields_schema
        .as_ref()
        .and_then(parse_model_effort);
    KiroModelInfo {
        model_id,
        model_name: m.model_name,
        description: m.description,
        rate: m.rate_multiplier,
        effort,
        max_input_tokens: m.token_limits.as_ref().and_then(|t| t.max_input_tokens),
        max_output_tokens: m.token_limits.as_ref().and_then(|t| t.max_output_tokens),
        input_types: m.supported_input_types,
        rate_unit: m.rate_unit,
        prompt_caching: m.prompt_caching.and_then(|p| p.supports_prompt_caching),
    }
}

pub async fn list_raw_kiro_models(
    access_token: &str,
    profile_arn: Option<&str>,
    region: Option<&str>,
    idp: Option<&str>,
) -> Result<Value, String> {
    let mut hdrs = auth_headers(access_token);
    hdrs.push(("accept".to_string(), "application/json".to_string()));
    let hdr_refs: Vec<(&str, &str)> = hdrs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    for arn in arn_candidates_for(access_token, profile_arn, region, idp, None).await {
        let url = {
            let mut qs = url::form_urlencoded::Serializer::new(String::new());
            qs.append_pair("origin", "AI_EDITOR");
            qs.append_pair("maxResults", "50");
            qs.append_pair("profileArn", &arn);
            format!("{}/ListAvailableModels?{}", q_endpoint(region), qs.finish())
        };
        let res = http_request(&url, "GET", &hdr_refs, None, None).await?;
        if res.ok {
            return res.json::<Value>();
        }
    }
    Err("所有 profileArn 候选都被拒".to_string())
}

pub async fn list_raw_api_key_models(api_key: &str, region: &str) -> Result<Value, String> {
    let mut hdrs = api_key_headers(api_key);
    hdrs.push(("accept".to_string(), "application/json".to_string()));
    let hdr_refs: Vec<(&str, &str)> = hdrs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let url = format!(
        "https://management.{region}.kiro.dev/List-Available-Models?origin=AI_EDITOR&maxResults=200"
    );
    let res = http_request(&url, "GET", &hdr_refs, None, None).await?;
    if !res.ok {
        return Err(format!(
            "HTTP {}: {}",
            res.status,
            truncate_chars(&res.text(), 200)
        ));
    }
    res.json::<Value>()
}

pub async fn list_api_key_models(api_key: &str, region: &str) -> Result<Vec<KiroModelInfo>, String> {
    let raw = list_raw_api_key_models(api_key, region).await?;
    let data: RawModelsPage = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for m in data
        .default_model
        .into_iter()
        .chain(data.models.unwrap_or_default())
    {
        let Some(id) = m.model_id.clone().filter(|s| !s.is_empty()) else {
            continue;
        };
        if seen.insert(id.clone()) {
            out.push(to_model_info(m, id));
        }
    }
    Ok(out)
}

async fn fetch_models_with_arn(
    access_token: &str,
    region: Option<&str>,
    profile_arn: Option<&str>,
) -> Result<Vec<KiroModelInfo>, (Option<u16>, String)> {
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let mut next_token: Option<String> = None;

    let mut hdrs = auth_headers(access_token);
    hdrs.push(("accept".to_string(), "application/json".to_string()));
    let hdr_refs: Vec<(&str, &str)> = hdrs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    loop {
        let url = {
            let mut qs = url::form_urlencoded::Serializer::new(String::new());
            qs.append_pair("origin", "AI_EDITOR");
            qs.append_pair("maxResults", "50");
            if let Some(arn) = profile_arn.filter(|s| !s.is_empty()) {
                qs.append_pair("profileArn", arn);
            }
            if let Some(ref nt) = next_token {
                qs.append_pair("nextToken", nt);
            }
            format!("{}/ListAvailableModels?{}", q_endpoint(region), qs.finish())
        };
        let res = http_request(&url, "GET", &hdr_refs, None, None)
            .await
            .map_err(|e| (None, e))?;
        if !res.ok {
            let msg = format!("HTTP {}: {}", res.status, truncate_chars(&res.text(), 200));
            return Err((Some(res.status), msg));
        }
        let data: RawModelsPage = res.json().map_err(|e| (None, e))?;
        for m in data
            .default_model
            .into_iter()
            .chain(data.models.unwrap_or_default())
        {
            let Some(id) = m.model_id.clone().filter(|s| !s.is_empty()) else {
                continue;
            };
            if seen.insert(id.clone()) {
                models.push(to_model_info(m, id));
            }
        }
        match data.next_token.filter(|s| !s.is_empty()) {
            Some(nt) => next_token = Some(nt),
            None => break,
        }
    }

    Ok(models)
}

pub async fn list_kiro_models(
    access_token: &str,
    profile_arn: Option<&str>,
    region: Option<&str>,
    idp: Option<&str>,
    auth_method: Option<&str>,
) -> Result<Vec<KiroModelInfo>, String> {
    let candidates = arn_candidates_for(access_token, profile_arn, region, idp, auth_method).await;
    let mut last_error: Option<String> = None;

    for candidate in candidates {
        match fetch_models_with_arn(access_token, region, Some(&candidate)).await {
            Ok(models) if !models.is_empty() => return Ok(models),
            Ok(_) => {}
            Err((status, msg)) => {
                last_error = Some(msg);
                if let Some(st) = status {
                    if !is_auth_status(st) {
                        break;
                    }
                }
            }
        }
    }

    if let Some(err) = last_error {
        Err(err)
    } else {
        Ok(Vec::new())
    }
}

// ============ 对话测活 ============

struct RawRecorder {
    raw: ChatRawAttempt,
    bytes: usize,
    started_at: i64,
}

impl RawRecorder {
    fn new(url: &str, request_headers: &[(String, String)], profile_arn: Option<Option<String>>) -> Self {
        let mut req_map = HashMap::new();
        for (k, v) in request_headers {
            req_map.insert(k.clone(), v.clone());
        }
        Self {
            raw: ChatRawAttempt {
                url: url.to_string(),
                profile_arn,
                request_headers: req_map,
                status: None,
                headers: HashMap::new(),
                frames: Vec::new(),
                body: None,
                outcome: "error".to_string(),
                error: None,
                duration_ms: 0,
                truncated: false,
            },
            bytes: 0,
            started_at: now_ms(),
        }
    }

    fn record_response(&mut self, status: u16, headers: &reqwest::header::HeaderMap) {
        self.raw.status = Some(status);
        for (k, v) in headers {
            let name = k.as_str().to_string();
            let lower = name.to_lowercase();
            if lower != "set-cookie" && lower != "authorization" {
                if let Ok(val) = v.to_str() {
                    self.raw.headers.insert(name, val.to_string());
                }
            }
        }
    }

    fn record_body(&mut self, text: &str) {
        self.raw.body = Some(if text.chars().count() > RAW_MAX_BODY {
            format!("{}…（已截断）", truncate_chars(text, RAW_MAX_BODY))
        } else {
            text.to_string()
        });
    }

    fn finish(&mut self, outcome: &str, error: Option<&str>) {
        self.raw.outcome = outcome.to_string();
        if let Some(e) = error {
            self.raw.error = Some(e.to_string());
        }
        self.raw.duration_ms = now_ms() - self.started_at;
    }

    fn add_frame(&mut self, frame: &EventFrame, data: &Map<String, Value>) {
        if self.raw.truncated {
            return;
        }
        let frame_type = frame
            .headers
            .get(":event-type")
            .or_else(|| frame.headers.get(":exception-type"))
            .or_else(|| frame.headers.get(":message-type"))
            .cloned()
            .unwrap_or_else(|| "?".to_string());

        let payload = if !frame.payload.is_empty() && data.is_empty() {
            match serde_json::from_slice::<Value>(&frame.payload) {
                Ok(v) => v,
                Err(_) => Value::String(String::from_utf8_lossy(&frame.payload).into_owned()),
            }
        } else {
            Value::Object(data.clone())
        };

        self.bytes += frame.payload.len();
        if self.raw.frames.len() >= RAW_MAX_FRAMES || self.bytes > RAW_MAX_BYTES {
            self.raw.truncated = true;
            return;
        }
        self.raw.frames.push(ChatRawFrame {
            frame_type,
            payload,
        });
    }
}

#[derive(Debug, Clone)]
pub struct ChatTestError {
    pub message: String,
    pub trace: ChatRawTrace,
}

impl std::fmt::Display for ChatTestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ChatTestError {}

fn context_prefix(model_id: &str) -> String {
    let now_local = chrono::Local::now();
    let now_utc = chrono::Utc::now();
    let local_str = now_local.format("%Y/%m/%d %H:%M:%S").to_string();
    let tz_str = now_local.format("%:z").to_string();
    let iso_str = now_utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let name = if model_id.is_empty() || model_id == AUTO_MODEL_ID {
        "auto（由 Kiro 按任务选择）"
    } else {
        model_id
    };
    format!(
        "<model_information>\nName: {name}\n</model_information>\n\n<current_date_and_time>\nLocal: {local_str} (UTC{tz_str})\nISO: {iso_str}\n</current_date_and_time>\n\n"
    )
}

fn build_payload(input: &ChatTestInput, profile_arn: Option<&str>) -> Value {
    let mut user_msg = Map::new();
    user_msg.insert(
        "content".to_string(),
        Value::String(format!("{}{}", context_prefix(&input.model_id), input.message)),
    );
    user_msg.insert("origin".to_string(), Value::String("AI_EDITOR".to_string()));
    user_msg.insert(
        "userInputMessageContext".to_string(),
        Value::Object(Map::new()),
    );
    if !input.model_id.is_empty() && input.model_id != AUTO_MODEL_ID {
        user_msg.insert(
            "modelId".to_string(),
            Value::String(normalize_model_id(&input.model_id)),
        );
    }

    let mut conv_state = Map::new();
    conv_state.insert(
        "agentContinuationId".to_string(),
        Value::String(uuid::Uuid::new_v4().to_string()),
    );
    conv_state.insert("agentTaskType".to_string(), Value::String("vibe".to_string()));
    conv_state.insert(
        "chatTriggerType".to_string(),
        Value::String("MANUAL".to_string()),
    );
    conv_state.insert(
        "conversationId".to_string(),
        Value::String(uuid::Uuid::new_v4().to_string()),
    );
    conv_state.insert(
        "currentMessage".to_string(),
        serde_json::json!({ "userInputMessage": Value::Object(user_msg) }),
    );

    let mut payload = Map::new();
    payload.insert("conversationState".to_string(), Value::Object(conv_state));
    if let Some(ref extra) = input.additional_model_request_fields {
        payload.insert("additionalModelRequestFields".to_string(), extra.clone());
    }
    if let Some(arn) = profile_arn.filter(|s| !s.is_empty()) {
        payload.insert("profileArn".to_string(), Value::String(arn.to_string()));
    }
    Value::Object(payload)
}

struct ChatStreamRead {
    text: String,
    first_byte_ms: i64,
    model_id: Option<String>,
    thinking_chars: usize,
}

async fn read_chat_stream(
    res: reqwest::Response,
    recorder: &mut RawRecorder,
    started_at: i64,
    on_delta: &(impl Fn(&str) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<ChatStreamRead, String> {
    let mut stream = res.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    let mut out = ChatStreamRead {
        text: String::new(),
        first_byte_ms: 0,
        model_id: None,
        thinking_chars: 0,
    };

    loop {
        let next_chunk = tokio::select! {
            _ = cancel.cancelled() => return Err("已取消".to_string()),
            item = stream.next() => item,
        };

        let Some(chunk_res) = next_chunk else {
            break;
        };
        let chunk = chunk_res.map_err(|e| e.to_string())?;
        buffer.extend_from_slice(&chunk);

        let (frames, rest) = take_frames(&buffer);
        buffer = rest;

        for frame in frames {
            let event_type = frame.headers.get(":event-type").map(String::as_str);
            let data = json_of(&frame.payload);
            recorder.add_frame(&frame, &data);

            if frame.headers.get(":message-type").map(String::as_str) == Some("exception")
                || frame.headers.contains_key(":exception-type")
            {
                let kind = frame
                    .headers
                    .get(":exception-type")
                    .map(String::as_str)
                    .unwrap_or("Exception");
                let msg = data.get("message").and_then(|v| v.as_str()).unwrap_or("");
                return Err(if msg.is_empty() {
                    kind.to_string()
                } else {
                    format!("{kind}: {msg}")
                });
            }

            if let Some(mid) = data
                .get("modelId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                out.model_id = Some(mid.to_string());
            }

            if event_type == Some("assistantResponseEvent") {
                if let Some(content) = data.get("content").and_then(|v| v.as_str()) {
                    if out.first_byte_ms == 0 {
                        out.first_byte_ms = now_ms() - started_at;
                    }
                    out.text.push_str(content);
                    on_delta(content);
                }
            }

            if event_type == Some("reasoningContentEvent") {
                let text = data
                    .get("reasoningContentEvent")
                    .and_then(|v| v.get("text"))
                    .and_then(|v| v.as_str())
                    .or_else(|| data.get("text").and_then(|v| v.as_str()));
                if let Some(t) = text {
                    out.thinking_chars += t.chars().count();
                }
            }
        }
    }

    Ok(out)
}

struct AttemptErr {
    status: Option<u16>,
    message: String,
    emitted: bool,
}

async fn stream_with_arn(
    input: &ChatTestInput,
    profile_arn: Option<&str>,
    on_delta: &(impl Fn(&str) + Send + Sync),
    trace: &mut Vec<ChatRawAttempt>,
    cancel: &CancellationToken,
) -> Result<ChatTestResult, AttemptErr> {
    let body_bytes = serde_json::to_vec(&build_payload(input, profile_arn))
        .map_err(|e| AttemptErr {
            status: None,
            message: e.to_string(),
            emitted: false,
        })?;
    let headers = auth_headers(&input.access_token);
    let hdr_refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    let endpoints = chat_endpoints();
    let mut last_error = String::new();

    for (index, url) in endpoints.iter().enumerate() {
        let started_at = now_ms();
        let mut recorder = RawRecorder::new(
            url,
            &headers,
            Some(profile_arn.map(ToString::to_string)),
        );
        let emitted = std::sync::atomic::AtomicBool::new(false);

        let res = match http_stream(
            url,
            "POST",
            &hdr_refs,
            Some(body_bytes.clone()),
            STREAM_CONNECT_TIMEOUT_MS,
            Some(cancel.clone()),
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                if cancel.is_cancelled() {
                    recorder.finish("cancelled", Some("已取消"));
                    trace.push(recorder.raw);
                    return Err(AttemptErr {
                        status: None,
                        message: "已取消".to_string(),
                        emitted: false,
                    });
                }
                last_error = e.clone();
                recorder.finish("error", Some(&e));
                trace.push(recorder.raw);
                if index == endpoints.len() - 1 {
                    return Err(AttemptErr {
                        status: None,
                        message: last_error,
                        emitted: false,
                    });
                }
                continue;
            }
        };

        let status = res.status().as_u16();
        recorder.record_response(status, res.headers());

        if !res.status().is_success() {
            let raw = res.text().await.unwrap_or_default();
            recorder.record_body(&raw);
            let snippet = truncate_chars(&raw, 300);
            last_error = format!(
                "HTTP {status}: {}",
                if snippet.is_empty() {
                    "没有响应体".to_string()
                } else {
                    snippet
                }
            );
            recorder.finish("error", Some(&last_error));
            trace.push(recorder.raw);

            if is_auth_status(status) || is_terminal_status(status) {
                return Err(AttemptErr {
                    status: Some(status),
                    message: last_error,
                    emitted: false,
                });
            }
            if index == endpoints.len() - 1 {
                return Err(AttemptErr {
                    status: Some(status),
                    message: last_error,
                    emitted: false,
                });
            }
            continue;
        }

        let delta_wrapper = |delta: &str| {
            emitted.store(true, std::sync::atomic::Ordering::Relaxed);
            on_delta(delta);
        };
        let stream_res =
            read_chat_stream(res, &mut recorder, started_at, &delta_wrapper, cancel).await;
        let was_emitted = emitted.load(std::sync::atomic::Ordering::Relaxed);

        match stream_res {
            Ok(read) => {
                if read.text.is_empty() {
                    last_error = if read.thinking_chars > 0 {
                        format!(
                            "只返回了 {} 字思考内容，没有正文",
                            read.thinking_chars
                        )
                    } else {
                        "接口返回了空响应，账号可能没有该模型的调用权限".to_string()
                    };
                    recorder.finish("error", Some(&last_error));
                    trace.push(recorder.raw);
                    if index < endpoints.len() - 1 {
                        continue;
                    }
                    return Err(AttemptErr {
                        status: None,
                        message: last_error,
                        emitted: was_emitted,
                    });
                }

                recorder.finish("success", None);
                trace.push(recorder.raw);
                let host = Url::parse(url)
                    .ok()
                    .and_then(|u| u.host_str().map(ToString::to_string))
                    .unwrap_or_else(|| url.clone());
                return Ok(ChatTestResult {
                    endpoint: host,
                    text: read.text,
                    raw: None,
                    first_byte_ms: read.first_byte_ms,
                    total_ms: now_ms() - started_at,
                    model_id: read.model_id,
                    thinking_chars: if read.thinking_chars > 0 {
                        Some(read.thinking_chars)
                    } else {
                        None
                    },
                });
            }
            Err(e) => {
                if cancel.is_cancelled() {
                    recorder.finish("cancelled", Some("已取消"));
                    trace.push(recorder.raw);
                    return Err(AttemptErr {
                        status: None,
                        message: "已取消".to_string(),
                        emitted: was_emitted,
                    });
                }
                last_error = e.clone();
                recorder.finish("error", Some(&e));
                trace.push(recorder.raw);
                if was_emitted || index == endpoints.len() - 1 {
                    return Err(AttemptErr {
                        status: None,
                        message: last_error,
                        emitted: was_emitted,
                    });
                }
            }
        }
    }

    Err(AttemptErr {
        status: None,
        message: if last_error.is_empty() {
            "对话测试失败".to_string()
        } else {
            last_error
        },
        emitted: false,
    })
}

pub async fn stream_kiro_chat(
    input: &ChatTestInput,
    on_delta: impl Fn(&str) + Send + Sync,
    cancel: CancellationToken,
) -> Result<ChatTestResult, ChatTestError> {
    let mut trace: Vec<ChatRawAttempt> = Vec::new();
    let candidates = arn_candidates_for(
        &input.access_token,
        input.profile_arn.as_deref(),
        input.region.as_deref(),
        input.idp.as_deref(),
        input.auth_method.as_deref(),
    )
    .await;

    let mut last_error = String::from("对话测试失败");
    let count = candidates.len();

    for (index, candidate) in candidates.into_iter().enumerate() {
        let started = std::sync::atomic::AtomicBool::new(false);
        let delta_cb = |d: &str| {
            started.store(true, std::sync::atomic::Ordering::Relaxed);
            on_delta(d);
        };
        match stream_with_arn(input, Some(&candidate), &delta_cb, &mut trace, &cancel).await {
            Ok(mut result) => {
                result.raw = Some(ChatRawTrace { attempts: trace });
                return Ok(result);
            }
            Err(err) => {
                last_error = err.message.clone();
                if cancel.is_cancelled() {
                    return Err(ChatTestError {
                        message: "已取消".to_string(),
                        trace: ChatRawTrace { attempts: trace },
                    });
                }
                let terminal = err.status.map(is_terminal_status).unwrap_or(false);
                let was_started = started.load(std::sync::atomic::Ordering::Relaxed);
                if was_started || err.emitted || index == count - 1 || terminal {
                    return Err(ChatTestError {
                        message: err.message,
                        trace: ChatRawTrace { attempts: trace },
                    });
                }
            }
        }
    }

    Err(ChatTestError {
        message: last_error,
        trace: ChatRawTrace { attempts: trace },
    })
}

pub async fn stream_api_key_chat(
    api_key: &str,
    region: &str,
    model_id: &str,
    message: &str,
    additional_model_request_fields: Option<Value>,
    on_delta: impl Fn(&str) + Send + Sync,
    cancel: CancellationToken,
) -> Result<ChatTestResult, ChatTestError> {
    if !api_key.starts_with("ksk_") {
        return Err(ChatTestError {
            message: "API Key 格式无效".to_string(),
            trace: ChatRawTrace {
                attempts: Vec::new(),
            },
        });
    }

    let chat_input = ChatTestInput {
        account_id: "api-key".to_string(),
        access_token: String::new(),
        model_id: model_id.to_string(),
        message: message.to_string(),
        profile_arn: None,
        region: Some(region.to_string()),
        idp: None,
        auth_method: None,
        additional_model_request_fields,
    };

    let url = api_key_chat_endpoint(region);
    let headers = api_key_headers(api_key);
    let hdr_refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let started_at = now_ms();
    let mut trace: Vec<ChatRawAttempt> = Vec::new();
    let mut recorder = RawRecorder::new(&url, &headers, None);

    let body_bytes = match serde_json::to_vec(&build_payload(&chat_input, None)) {
        Ok(b) => b,
        Err(e) => {
            let msg = e.to_string();
            recorder.finish("error", Some(&msg));
            trace.push(recorder.raw);
            return Err(ChatTestError {
                message: msg,
                trace: ChatRawTrace { attempts: trace },
            });
        }
    };

    let res = match http_stream(
        &url,
        "POST",
        &hdr_refs,
        Some(body_bytes),
        STREAM_CONNECT_TIMEOUT_MS,
        Some(cancel.clone()),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            if cancel.is_cancelled() {
                recorder.finish("cancelled", Some("已取消"));
                trace.push(recorder.raw);
                return Err(ChatTestError {
                    message: "已取消".to_string(),
                    trace: ChatRawTrace { attempts: trace },
                });
            }
            recorder.finish("error", Some(&e));
            trace.push(recorder.raw);
            return Err(ChatTestError {
                message: e,
                trace: ChatRawTrace { attempts: trace },
            });
        }
    };

    let status = res.status().as_u16();
    recorder.record_response(status, res.headers());

    if !res.status().is_success() {
        let raw = res.text().await.unwrap_or_default();
        recorder.record_body(&raw);
        let snippet = truncate_chars(&raw, 300);
        let msg = format!(
            "HTTP {status}: {}",
            if snippet.is_empty() {
                "没有响应体".to_string()
            } else {
                snippet
            }
        );
        recorder.finish("error", Some(&msg));
        trace.push(recorder.raw);
        return Err(ChatTestError {
            message: msg,
            trace: ChatRawTrace { attempts: trace },
        });
    }

    match read_chat_stream(res, &mut recorder, started_at, &on_delta, &cancel).await {
        Ok(read) => {
            if read.text.is_empty() {
                let msg = if read.thinking_chars > 0 {
                    format!(
                        "只返回了 {} 字思考内容，没有正文",
                        read.thinking_chars
                    )
                } else {
                    "接口返回了空响应，Key 可能没有该模型的调用权限或额度已用尽".to_string()
                };
                recorder.finish("error", Some(&msg));
                trace.push(recorder.raw);
                return Err(ChatTestError {
                    message: msg,
                    trace: ChatRawTrace { attempts: trace },
                });
            }
            recorder.finish("success", None);
            trace.push(recorder.raw);
            let host = Url::parse(&url)
                .ok()
                .and_then(|u| u.host_str().map(ToString::to_string))
                .unwrap_or(url);
            Ok(ChatTestResult {
                endpoint: host,
                text: read.text,
                raw: Some(ChatRawTrace { attempts: trace }),
                first_byte_ms: read.first_byte_ms,
                total_ms: now_ms() - started_at,
                model_id: read.model_id,
                thinking_chars: if read.thinking_chars > 0 {
                    Some(read.thinking_chars)
                } else {
                    None
                },
            })
        }
        Err(e) => {
            if cancel.is_cancelled() {
                recorder.finish("cancelled", Some("已取消"));
                trace.push(recorder.raw);
                return Err(ChatTestError {
                    message: "已取消".to_string(),
                    trace: ChatRawTrace { attempts: trace },
                });
            }
            recorder.finish("error", Some(&e));
            trace.push(recorder.raw);
            Err(ChatTestError {
                message: e,
                trace: ChatRawTrace { attempts: trace },
            })
        }
    }
}
