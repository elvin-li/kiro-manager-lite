use crate::proxy::clients::{build_codex_catalog, read_codex_template};
use crate::kiro::endpoints::q_endpoint;
use crate::kiro::web_search::{format_search_results, kiro_web_search, WebSearchCredentials};
use crate::logging::log;
use crate::net::{http_request, set_keep_alive};
use crate::proxy::cache_meter::{meter_prompt_cache, prompt_prefixes, PromptPrefixes};
use crate::proxy::convert::{
    build_anthropic_response, build_gemini_response, build_kiro_payload_with_session,
    build_open_ai_response, build_responses_response, estimate_tokens, map_proxy_model,
    normalize_anthropic_request, normalize_gemini_request, normalize_open_ai_request,
    normalize_responses_request, normalize_stop_reason, resolve_effort, web_search_tool_spec,
    AnthropicSseState, CollectedResult, EffortInput, GeminiSseState, NormMessage, NormToolResult,
    NormToolResultContent, NormToolUse, NormalizedRequest, OpenAiSseState, ResponsesSseState,
    ServerSearchBlock, SseWriter, StreamToolCall, StreamUsage, WebSearchResultBlockItem,
    MAX_WEB_SEARCH_ROUNDS, WEB_SEARCH_TOOL,
};
use crate::proxy::keys::{check_proxy_key, record_key_usage, KeyCheck};
use crate::proxy::log_store::{
    bind_proxy_log_source, empty_stats, flush_proxy_logs, load_proxy_logs,
    schedule_proxy_log_flush, ProxyStats, LOG_CAPACITY,
};
use crate::proxy::search_memory::{remember_search, restore_search_results, search_marker};
use crate::proxy::session::{resolve_session, SessionSeed};
use crate::proxy::upstream::{
    call_upstream, cached_model_ids, ensure_token as ensure_proxy_token, fetch_proxy_models,
    pool_members, pool_options_from, CallOptions, PoolIdentity, PoolMember, UpstreamCallbacks,
    UpstreamError, UpstreamResult,
};
use crate::proxy::usage_store::{
    account_usage, clear_account_usage, flush_usage, schedule_usage_flush, with_account_usage,
};
use crate::kiro::chat::{api_key_headers, arn_candidates_for, auth_headers};
use crate::store::{get_proxy_config, get_proxy_models, view_account_data};
use crate::types::{
    build_model_request_fields, KiroModelInfo, ProxyAccountUsage, ProxyConfig, ProxyLogEntry,
    ProxyModelCache, ProxyStatus, ProxyStreamEvents, FALLBACK_MODEL_IDS,
};
use crate::utils::now_ms;
use axum::body::Body;
use axum::extract::DefaultBodyLimit;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Router;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::Stream;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use crate::events::{emit, AppEvent};
use crate::runtime::spawn;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::task::{Context, Poll};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const KEEP_ALIVE_MIN_SEC: u64 = 1;
const KEEP_ALIVE_MAX_SEC: u64 = 600;
const HEARTBEAT_MIN_SEC: u64 = 5;
const HEARTBEAT_MAX_SEC: u64 = 120;
const PAYLOAD_LIMIT_MIN_KB: u64 = 256;
const PAYLOAD_LIMIT_MAX_KB: u64 = 204_800;
const TRY_BODY_LIMIT: usize = 1_000_000;
const TRY_TIMEOUT_MS: u64 = 120_000;

struct ServerRuntime {
    config: ProxyConfig,
    running: bool,
    started_at: i64,
    last_error: String,
    stats: ProxyStats,
    logs: Vec<ProxyLogEntry>,
    next_log_id: u64,
    app_version: String,
    shutdown: Option<CancellationToken>,
    pending_push: HashSet<u64>,
    push_scheduled: bool,
    persisted_loaded: bool,
}

static SERVER_STATE: OnceLock<Mutex<ServerRuntime>> = OnceLock::new();
static START_STOP_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn state() -> &'static Mutex<ServerRuntime> {
    SERVER_STATE.get_or_init(|| {
        Mutex::new(ServerRuntime {
            config: ProxyConfig::default(),
            running: false,
            started_at: 0,
            last_error: String::new(),
            stats: empty_stats(),
            logs: Vec::new(),
            next_log_id: 1,
            app_version: "0.0.0".to_string(),
            shutdown: None,
            pending_push: HashSet::new(),
            push_scheduled: false,
            persisted_loaded: false,
        })
    })
}

fn ensure_persisted_loaded() {
    let should_bind = {
        let mut g = state().lock().unwrap();
        if g.persisted_loaded {
            false
        } else {
            g.persisted_loaded = true;
            let (logs, stats) = load_proxy_logs();
            let max_id = logs.iter().map(|e| e.id).max().unwrap_or(0);
            g.logs = logs;
            g.stats = stats;
            g.next_log_id = max_id + 1;
            true
        }
    };
    if should_bind {
        bind_proxy_log_source(|| {
            let g = state().lock().unwrap();
            (g.logs.clone(), g.stats.clone())
        });
    }
}

fn clamp_u64(value: u64, min: u64, max: u64, fallback: u64) -> u64 {
    if value == 0 && min > 0 {
        fallback.clamp(min, max)
    } else {
        value.clamp(min, max)
    }
}

fn apply_network_config(next: &ProxyConfig) {
    let default_ka = ProxyConfig::default().upstream_keep_alive_sec;
    let ka = clamp_u64(
        next.upstream_keep_alive_sec,
        KEEP_ALIVE_MIN_SEC,
        KEEP_ALIVE_MAX_SEC,
        default_ka,
    );
    set_keep_alive(ka);
}

fn heartbeat_idle_ms(cfg: &ProxyConfig) -> i64 {
    if !cfg.heartbeat_enabled {
        return 0;
    }
    let default_hb = ProxyConfig::default().heartbeat_interval_sec;
    let sec = clamp_u64(
        cfg.heartbeat_interval_sec,
        HEARTBEAT_MIN_SEC,
        HEARTBEAT_MAX_SEC,
        default_hb,
    );
    (sec * 1000) as i64
}

fn payload_limit_bytes(cfg: &ProxyConfig) -> usize {
    let default_kb = ProxyConfig::default().payload_limit_kb;
    let kb = if cfg.payload_limit_kb == 0 {
        default_kb
    } else {
        cfg.payload_limit_kb
    };
    (kb.clamp(PAYLOAD_LIMIT_MIN_KB, PAYLOAD_LIMIT_MAX_KB) as usize) * 1024
}

pub fn init_proxy_server(version: &str) {
    ensure_persisted_loaded();
    let cfg = get_proxy_config();
    {
        let mut g = state().lock().unwrap();
        if !version.is_empty() {
            g.app_version = version.to_string();
        }
        g.config = cfg.clone();
    }
    apply_network_config(&cfg);
    if cfg.auto_start {
        spawn(async move {
            if let Err(e) = start_proxy().await {
                log("warn", &format!("[Proxy] 自动启动失败：{e}"));
            }
        });
    }
}

// ============ 状态 ============

fn host_of(cfg: &ProxyConfig) -> &'static str {
    if cfg.allow_lan {
        "0.0.0.0"
    } else {
        "127.0.0.1"
    }
}

fn build_status_locked(g: &ServerRuntime) -> ProxyStatus {
    ProxyStatus {
        running: g.running,
        port: g.config.port,
        base_url: format!("http://127.0.0.1:{}", g.config.port),
        started_at: if g.started_at > 0 {
            Some(g.started_at)
        } else {
            None
        },
        error: if g.last_error.is_empty() {
            None
        } else {
            Some(g.last_error.clone())
        },
        requests: g.stats.requests,
        succeeded: g.stats.succeeded,
        failed: g.stats.failed,
        credits: g.stats.credits,
        input_tokens: g.stats.input_tokens,
        output_tokens: g.stats.output_tokens,
    }
}

pub fn proxy_status() -> ProxyStatus {
    ensure_persisted_loaded();
    let g = state().lock().unwrap();
    build_status_locked(&g)
}

fn push_status() {
    let status = {
        let g = state().lock().unwrap();
        build_status_locked(&g)
    };
    emit(AppEvent::ProxyStatusChanged(status));
}

// ============ 日志 ============

fn input_types_of(messages: &[NormMessage]) -> Vec<String> {
    let Some(last) = messages.iter().rev().find(|m| m.role == "user") else {
        return Vec::new();
    };
    let mut types = Vec::new();
    if !last.text.trim().is_empty() {
        types.push("text".to_string());
    }
    if !last.images.is_empty() {
        types.push("image".to_string());
    }
    if !last.tool_results.is_empty() {
        types.push("toolResult".to_string());
    }
    types
}

fn mark_output(entry: &mut ProxyLogEntry, typ: &str) {
    if !entry.output_types.iter().any(|t| t == typ) {
        entry.output_types.push(typ.to_string());
    }
}

fn new_log(mut record: ProxyLogEntry) -> (Arc<Mutex<ProxyLogEntry>>, bool) {
    ensure_persisted_loaded();
    let (tracked, log_enabled) = {
        let mut g = state().lock().unwrap();
        record.id = g.next_log_id;
        g.next_log_id += 1;
        record.at = now_ms();
        let enabled = g.config.log_requests;
        if enabled {
            g.logs.insert(0, record.clone());
            if g.logs.len() > LOG_CAPACITY {
                g.logs.truncate(LOG_CAPACITY);
            }
        }
        (enabled, enabled)
    };
    if log_enabled {
        emit(AppEvent::ProxyLogUpdated(Some(record.clone())));
        schedule_proxy_log_flush();
    }
    (Arc::new(Mutex::new(record)), tracked)
}

fn touch_log(entry: &Arc<Mutex<ProxyLogEntry>>, tracked: bool, immediate: bool) {
    if !tracked {
        return;
    }
    let snapshot = entry.lock().unwrap().clone();
    let entry_id = snapshot.id;
    let mut emit_now: Option<ProxyLogEntry> = None;
    let mut spawn_debounce = false;

    {
        let mut g = state().lock().unwrap();
        if let Some(slot) = g.logs.iter_mut().find(|e| e.id == entry_id) {
            *slot = snapshot.clone();
        }
        if immediate {
            g.pending_push.remove(&entry_id);
            emit_now = Some(snapshot);
        } else {
            g.pending_push.insert(entry_id);
            if !g.push_scheduled {
                g.push_scheduled = true;
                spawn_debounce = true;
            }
        }
    }

    schedule_proxy_log_flush();

    if let Some(item) = emit_now {
        emit(AppEvent::ProxyLogUpdated(Some(item)));
    }

    if spawn_debounce {
        spawn(async {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            let items = {
                let mut g = state().lock().unwrap();
                g.push_scheduled = false;
                let ids: HashSet<u64> = g.pending_push.drain().collect();
                g.logs
                    .iter()
                    .filter(|e| ids.contains(&e.id))
                    .cloned()
                    .collect::<Vec<_>>()
            };
            for item in items {
                emit(AppEvent::ProxyLogUpdated(Some(item)));
            }
        });
    }
}

pub fn proxy_logs() -> Vec<ProxyLogEntry> {
    ensure_persisted_loaded();
    state().lock().unwrap().logs.clone()
}

pub fn clear_proxy_logs() {
    ensure_persisted_loaded();
    {
        let mut g = state().lock().unwrap();
        g.logs.clear();
        g.pending_push.clear();
    }
    emit(AppEvent::ProxyLogUpdated(None));
    flush_proxy_logs();
}

pub fn reset_proxy_stats() -> ProxyStatus {
    ensure_persisted_loaded();
    {
        let mut g = state().lock().unwrap();
        g.stats = empty_stats();
    }
    push_status();
    flush_proxy_logs();
    proxy_status()
}

// ============ 按账号累计用量 ============

fn record_usage(
    account_id: &str,
    account_email: &str,
    credits: f64,
    failed: bool,
    input_tokens: u64,
    output_tokens: u64,
    duration_ms: i64,
) {
    with_account_usage(|usage| {
        let now = now_ms();
        if let Some(item) = usage.iter_mut().find(|u| u.account_id == account_id) {
            item.email = account_email.to_string();
            item.requests += 1;
            if failed {
                item.failed += 1;
            }
            item.credits += credits;
            item.input_tokens = Some(item.input_tokens.unwrap_or(0) + input_tokens);
            item.output_tokens = Some(item.output_tokens.unwrap_or(0) + output_tokens);
            item.total_response_ms = Some(item.total_response_ms.unwrap_or(0) + duration_ms);
            item.last_used_at = now;
        } else {
            usage.push(ProxyAccountUsage {
                account_id: account_id.to_string(),
                email: account_email.to_string(),
                requests: 1,
                failed: if failed { 1 } else { 0 },
                credits,
                last_used_at: now,
                input_tokens: Some(input_tokens),
                output_tokens: Some(output_tokens),
                total_response_ms: Some(duration_ms),
            });
        }
    });
    schedule_usage_flush();
}

pub fn proxy_usage() -> Vec<ProxyAccountUsage> {
    account_usage()
}

pub fn clear_proxy_usage() {
    clear_account_usage();
}

// ============ 模型列表 ============

pub fn proxy_models() -> Option<ProxyModelCache> {
    get_proxy_models()
}

pub async fn refresh_proxy_models() -> Result<ProxyModelCache, String> {
    let cfg = get_proxy_config();
    {
        let mut g = state().lock().unwrap();
        g.config = cfg.clone();
    }
    let cache = fetch_proxy_models(&pool_options_from(&cfg)).await?;
    log(
        "info",
        &format!(
            "[Proxy] 已从 {} 拉取 {} 个模型",
            cache.account_email,
            cache.models.len()
        ),
    );
    Ok(cache)
}

fn current_models() -> Vec<KiroModelInfo> {
    get_proxy_models()
        .map(|c| c.models)
        .unwrap_or_else(|| {
            FALLBACK_MODEL_IDS
                .iter()
                .map(|&id| KiroModelInfo {
                    model_id: id.to_string(),
                    ..Default::default()
                })
                .collect()
        })
}

fn codex_catalog(cfg: &ProxyConfig) -> Option<Value> {
    let template = read_codex_template()?;
    Some(build_codex_catalog(
        &template,
        &current_models(),
        &cfg.default_model,
        &cfg.default_effort,
    ))
}

// ============ 搜索与原始模型自检 ============

async fn search_with_pool(query: &str, cfg: &ProxyConfig) -> Result<Vec<crate::kiro::web_search::WebSearchResult>, String> {
    let members = pool_members(&pool_options_from(cfg));
    if members.is_empty() {
        return Err("没有可用账号".to_string());
    }

    let mut last_error = "没有可用账号".to_string();
    for member in members.into_iter().take(5) {
        let email = member.email().to_string();
        let res = match member {
            PoolMember::ApiKey { key, .. } => {
                kiro_web_search(
                    query,
                    WebSearchCredentials {
                        access_token: key.key,
                        profile_arn: None,
                        region: Some(key.region),
                        api_key: true,
                    },
                )
                .await
            }
            PoolMember::Account { account, .. } => match ensure_proxy_token(&account).await {
                Ok(ready) => {
                    let arn = ready
                        .profile_arn
                        .clone()
                        .or_else(|| ready.credentials.profile_arn.clone());
                    kiro_web_search(
                        query,
                        WebSearchCredentials {
                            access_token: ready.credentials.access_token,
                            profile_arn: arn,
                            region: ready.credentials.region,
                            api_key: false,
                        },
                    )
                    .await
                }
                Err(e) => Err(e),
            },
        };

        match res {
            Ok(results) => return Ok(results),
            Err(e) => {
                log("warn", &format!("[WebSearch] {email} 搜索失败：{e}"));
                last_error = e;
            }
        }
    }
    Err(last_error)
}

async fn raw_kiro_models(cfg: &ProxyConfig) -> Result<Value, String> {
    let members = pool_members(&pool_options_from(cfg));
    let Some(first) = members.into_iter().next() else {
        return Err("没有可用账号".to_string());
    };
    match first {
        PoolMember::ApiKey { key, .. } => {
            let url = format!(
                "https://management.{}.kiro.dev/List-Available-Models?origin=AI_EDITOR&maxResults=200",
                key.region
            );
            let mut hdrs: Vec<(String, String)> = api_key_headers(&key.key)
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect();
            hdrs.push(("accept".to_string(), "application/json".to_string()));
            let hdr_refs: Vec<(&str, &str)> = hdrs
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let res = http_request(&url, "GET", &hdr_refs, None, Some(30_000)).await?;
            if !res.ok {
                let raw = res.text();
                return Err(format!(
                    "HTTP {}: {}",
                    res.status,
                    crate::utils::truncate_chars(&raw, 200)
                ));
            }
            res.json::<Value>()
        }
        PoolMember::Account { account, .. } => {
            let ready = ensure_proxy_token(&account).await?;
            let arn_prop = ready
                .profile_arn
                .as_deref()
                .or(ready.credentials.profile_arn.as_deref());
            let candidates = arn_candidates_for(
                &ready.credentials.access_token,
                arn_prop,
                ready.credentials.region.as_deref(),
                Some(&ready.idp),
                ready.credentials.auth_method.as_deref(),
            )
            .await;

            let base_ep = q_endpoint(ready.credentials.region.as_deref());
            for arn in candidates {
                let mut u = url::Url::parse(&format!("{base_ep}/ListAvailableModels"))
                    .map_err(|e| e.to_string())?;
                u.query_pairs_mut()
                    .append_pair("origin", "AI_EDITOR")
                    .append_pair("maxResults", "50")
                    .append_pair("profileArn", &arn);

                let mut hdrs: Vec<(String, String)> = auth_headers(&ready.credentials.access_token)
                    .into_iter()
                    .map(|(k, v)| (k.into(), v.into()))
                    .collect();
                hdrs.push(("accept".to_string(), "application/json".to_string()));
                let hdr_refs: Vec<(&str, &str)> = hdrs
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                if let Ok(res) =
                    http_request(u.as_str(), "GET", &hdr_refs, None, Some(30_000)).await
                {
                    if res.ok {
                        return res.json::<Value>();
                    }
                }
            }
            Err("所有 profileArn 候选都被拒".to_string())
        }
    }
}

// ============ 模型列表响应 & 管理端点 ============

fn model_family(id: &str) -> String {
    let lower = id.to_lowercase();
    if lower == "auto" {
        return "auto".to_string();
    }
    if lower.contains("opus") {
        return "claude-opus".to_string();
    }
    if lower.contains("sonnet") {
        return "claude-sonnet".to_string();
    }
    if lower.contains("haiku") {
        return "claude-haiku".to_string();
    }
    if lower.contains("glm") {
        return "glm".to_string();
    }
    let parts: Vec<&str> = lower.split(['.', '-']).take(2).collect();
    if parts.is_empty() {
        lower
    } else {
        parts.join("-")
    }
}

fn model_entry(model: &KiroModelInfo, created: i64) -> Value {
    let id = &model.model_id;
    let name = model
        .model_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    let context = model.max_input_tokens.unwrap_or(200_000);
    let output = model.max_output_tokens.unwrap_or(64_000);
    let input_types: Vec<String> = model
        .input_types
        .as_ref()
        .filter(|v| !v.is_empty())
        .cloned()
        .unwrap_or_else(|| vec!["TEXT".to_string(), "IMAGE".to_string()]);
    let image = input_types.iter().any(|t| t == "IMAGE");
    let efforts = model
        .effort
        .as_ref()
        .map(|e| e.options.clone())
        .unwrap_or_default();
    let reasoning = !efforts.is_empty();
    let mut input_modalities = vec!["text"];
    if image {
        input_modalities.push("image");
    }
    let interleaved = if reasoning {
        json!({ "field": "reasoning_content" })
    } else {
        json!(false)
    };

    let mut obj = Map::new();
    obj.insert("id".to_string(), json!(id));
    obj.insert("object".to_string(), json!("model"));
    obj.insert("created".to_string(), json!(created));
    obj.insert("owned_by".to_string(), json!("kiro"));
    obj.insert("name".to_string(), json!(name));
    obj.insert("display_name".to_string(), json!(name));
    obj.insert("model_name".to_string(), json!(name));
    obj.insert(
        "description".to_string(),
        json!(model.description.as_deref().unwrap_or("")),
    );
    obj.insert("family".to_string(), json!(model_family(id)));
    obj.insert("release_date".to_string(), json!(""));

    obj.insert("context_length".to_string(), json!(context));
    obj.insert("max_tokens".to_string(), json!(output));
    obj.insert("max_input_tokens".to_string(), json!(context));
    obj.insert("max_output_tokens".to_string(), json!(output));
    obj.insert(
        "limit".to_string(),
        json!({ "context": context, "input": context, "output": output }),
    );

    obj.insert("attachment".to_string(), json!(image));
    obj.insert("reasoning".to_string(), json!(reasoning));
    obj.insert("temperature".to_string(), json!(true));
    obj.insert("tool_call".to_string(), json!(true));
    obj.insert("interleaved".to_string(), interleaved.clone());
    obj.insert(
        "modalities".to_string(),
        json!({ "input": input_modalities, "output": ["text"] }),
    );
    obj.insert(
        "capabilities".to_string(),
        json!({
            "temperature": true,
            "reasoning": reasoning,
            "attachment": image,
            "toolcall": true,
            "input": { "text": true, "audio": false, "image": image, "video": false, "pdf": false },
            "output": { "text": true, "audio": false, "image": false, "video": false, "pdf": false },
            "interleaved": interleaved
        }),
    );
    obj.insert(
        "cost".to_string(),
        json!({ "input": 0, "output": 0, "cache_read": 0, "cache_write": 0 }),
    );

    obj.insert("inputTypes".to_string(), json!(input_types));
    obj.insert(
        "rateMultiplier".to_string(),
        model.rate.map(|r| json!(r)).unwrap_or(Value::Null),
    );
    obj.insert(
        "rateUnit".to_string(),
        json!(model.rate_unit.as_deref().unwrap_or("Credit")),
    );
    obj.insert("supportsThinking".to_string(), json!(reasoning));
    obj.insert(
        "supportsPromptCaching".to_string(),
        json!(model.prompt_caching.unwrap_or(false)),
    );
    if reasoning {
        obj.insert("thinkingEfforts".to_string(), json!(efforts));
        obj.insert(
            "defaultThinkingEffort".to_string(),
            model
                .effort
                .as_ref()
                .and_then(|e| e.default.as_deref())
                .map(|d| json!(d))
                .unwrap_or(Value::Null),
        );
        obj.insert(
            "thinkingSchemaPath".to_string(),
            model
                .effort
                .as_ref()
                .and_then(|e| e.path.first())
                .map(|p| json!(p))
                .unwrap_or(Value::Null),
        );
    }
    obj.insert("permission".to_string(), json!([]));
    obj.insert("root".to_string(), json!(id));
    obj.insert("parent".to_string(), Value::Null);
    Value::Object(obj)
}

fn model_list() -> Value {
    let created = now_ms() / 1000;
    let data: Vec<Value> = current_models()
        .iter()
        .map(|m| model_entry(m, created))
        .collect();
    json!({ "object": "list", "data": data })
}

fn gemini_model_list() -> Value {
    let models: Vec<Value> = current_models()
        .iter()
        .map(|m| {
            json!({
                "name": format!("models/{}", m.model_id),
                "baseModelId": m.model_id,
                "version": "001",
                "displayName": m.model_name.as_deref().unwrap_or(&m.model_id),
                "description": m.description.as_deref().unwrap_or(""),
                "inputTokenLimit": m.max_input_tokens.unwrap_or(200_000),
                "outputTokenLimit": m.max_output_tokens.unwrap_or(64_000),
                "supportedGenerationMethods": ["generateContent", "streamGenerateContent"]
            })
        })
        .collect();
    json!({ "models": models })
}

fn pool_ids(cfg: &ProxyConfig) -> HashSet<String> {
    pool_members(&pool_options_from(cfg))
        .into_iter()
        .map(|m| m.id().to_string())
        .collect()
}

fn uptime_ms_locked(g: &ServerRuntime) -> i64 {
    if g.running && g.started_at > 0 {
        (now_ms() - g.started_at).max(0)
    } else {
        0
    }
}

fn health_payload() -> Value {
    ensure_persisted_loaded();
    let (cfg, version, stats, uptime) = {
        let g = state().lock().unwrap();
        (
            g.config.clone(),
            g.app_version.clone(),
            g.stats.clone(),
            uptime_ms_locked(&g),
        )
    };
    let total_accounts = view_account_data().accounts.len();
    let avail = pool_ids(&cfg).len();
    json!({
        "status": "ok",
        "version": version,
        "running": true,
        "accounts": total_accounts,
        "availableAccounts": avail,
        "stats": {
            "totalRequests": stats.requests,
            "successRequests": stats.succeeded,
            "failedRequests": stats.failed,
            "totalTokens": stats.input_tokens + stats.output_tokens,
            "uptime": uptime
        }
    })
}

fn recent_request(entry: &ProxyLogEntry) -> Value {
    let mut obj = Map::new();
    obj.insert("timestamp".to_string(), json!(entry.at));
    obj.insert("path".to_string(), json!(entry.path));
    obj.insert("model".to_string(), json!(entry.model));
    obj.insert("kiroModel".to_string(), json!(entry.kiro_model));
    obj.insert(
        "accountId".to_string(),
        json!(entry.account_id.as_deref().unwrap_or("unknown")),
    );
    obj.insert("inputTokens".to_string(), json!(entry.input_tokens.unwrap_or(0)));
    obj.insert("outputTokens".to_string(), json!(entry.output_tokens.unwrap_or(0)));
    if let Some(credits) = entry.credits {
        obj.insert("credits".to_string(), json!(credits));
    }
    obj.insert("responseTime".to_string(), json!(entry.duration_ms.unwrap_or(0)));
    obj.insert("success".to_string(), json!(entry.state == "success"));
    if let Some(err) = entry.error.as_deref().filter(|s| !s.is_empty()) {
        obj.insert("error".to_string(), json!(err));
    }
    Value::Object(obj)
}

fn recent_requests(logs: &[ProxyLogEntry], n: usize) -> Vec<Value> {
    let mut picked: Vec<&ProxyLogEntry> = logs
        .iter()
        .filter(|e| e.state == "success" || e.state == "error")
        .take(n)
        .collect();
    picked.reverse();
    picked.into_iter().map(recent_request).collect()
}

fn admin_route(path: &str, query_limit: Option<usize>) -> Option<Value> {
    ensure_persisted_loaded();
    if path == "/admin/stats" {
        let (stats, running, started_at, uptime, recent) = {
            let g = state().lock().unwrap();
            (
                g.stats.clone(),
                g.running,
                g.started_at,
                uptime_ms_locked(&g),
                recent_requests(&g.logs, 50),
            )
        };
        let all = account_usage();
        let mut account_stats = Map::new();
        for item in all {
            let input = item.input_tokens.unwrap_or(0);
            let output = item.output_tokens.unwrap_or(0);
            let total_ms = item.total_response_ms.unwrap_or(0);
            let avg = if item.requests > 0 {
                (total_ms as f64 / item.requests as f64).round() as i64
            } else {
                0
            };
            account_stats.insert(
                item.account_id,
                json!({
                    "email": item.email,
                    "requests": item.requests,
                    "tokens": input + output,
                    "inputTokens": input,
                    "outputTokens": output,
                    "errors": item.failed,
                    "credits": item.credits,
                    "lastUsed": item.last_used_at,
                    "avgResponseTime": avg,
                    "totalResponseTime": total_ms
                }),
            );
        }
        let success_rate = if stats.requests > 0 {
            stats.succeeded as f64 / stats.requests as f64
        } else {
            0.0
        };
        return Some(json!({
            "totalRequests": stats.requests,
            "successRequests": stats.succeeded,
            "failedRequests": stats.failed,
            "totalTokens": stats.input_tokens + stats.output_tokens,
            "inputTokens": stats.input_tokens,
            "outputTokens": stats.output_tokens,
            "uptime": uptime,
            "startTime": if started_at > 0 { json!(started_at) } else { Value::Null },
            "accountStats": Value::Object(account_stats),
            "recentRequests": recent,
            "running": running,
            "credits": stats.credits,
            "successRate": success_rate
        }));
    }

    if path == "/admin/accounts" {
        let cfg = state().lock().unwrap().config.clone();
        let pool = pool_ids(&cfg);
        let usage_map: HashMap<String, ProxyAccountUsage> = account_usage()
            .into_iter()
            .map(|u| (u.account_id.clone(), u))
            .collect();
        let accounts: Vec<Value> = view_account_data()
            .accounts
            .into_iter()
            .map(|account| {
                let used = usage_map.get(&account.id);
                let sub = account
                    .subscription
                    .title
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&account.subscription.sub_type);
                json!({
                    "id": account.id,
                    "email": account.email,
                    "isAvailable": pool.contains(&account.id),
                    "lastUsed": used.map(|u| u.last_used_at).unwrap_or(0),
                    "requestCount": used.map(|u| u.requests).unwrap_or(0),
                    "errorCount": used.map(|u| u.failed).unwrap_or(0),
                    "expiresAt": account.credentials.expires_at,
                    "authMethod": account.idp,
                    "nickname": account.nickname,
                    "status": account.status,
                    "subscription": sub,
                    "usage": { "current": account.usage.current, "limit": account.usage.limit },
                    "credits": used.map(|u| u.credits).unwrap_or(0.0)
                })
            })
            .collect();
        let available = accounts
            .iter()
            .filter(|a| a.get("isAvailable").and_then(|v| v.as_bool()) == Some(true))
            .count();
        return Some(json!({
            "total": accounts.len(),
            "available": available,
            "mode": cfg.account_mode,
            "accounts": accounts
        }));
    }

    if path == "/admin/logs" {
        let limit = query_limit.unwrap_or(100).clamp(1, LOG_CAPACITY);
        let g = state().lock().unwrap();
        let recent = recent_requests(&g.logs, limit);
        let total = g.logs.len();
        let slice: Vec<ProxyLogEntry> = g.logs.iter().take(limit).cloned().collect();
        return Some(json!({
            "recentRequests": recent,
            "total": total,
            "logs": slice
        }));
    }

    None
}

// ============ HTTP 辅助 & 鉴权 ============

fn json_response(status: u16, body: Value) -> Response {
    let text = serde_json::to_string(&body).unwrap_or_else(|_| "{}".to_string());
    let st = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (
        st,
        [
            ("content-type", "application/json; charset=utf-8"),
            ("access-control-allow-origin", "*"),
        ],
        text,
    )
        .into_response()
}

fn error_response(protocol: &str, status: u16, message: &str) -> Response {
    if protocol == "anthropic" {
        return json_response(
            status,
            json!({
                "type": "error",
                "error": {
                    "type": if status == 401 { "authentication_error" } else { "api_error" },
                    "message": message
                }
            }),
        );
    }
    if protocol == "gemini" {
        let status_text = match status {
            401 => "UNAUTHENTICATED",
            429 => "RESOURCE_EXHAUSTED",
            400 => "INVALID_ARGUMENT",
            _ => "INTERNAL",
        };
        return json_response(
            status,
            json!({
                "error": { "code": status, "message": message, "status": status_text }
            }),
        );
    }
    json_response(
        status,
        json!({
            "error": {
                "message": message,
                "type": if status == 401 { "invalid_request_error" } else { "server_error" },
                "code": null
            }
        }),
    )
}

fn query_param(uri: &Uri, name: &str) -> Option<String> {
    let q = uri.query()?;
    url::form_urlencoded::parse(q.as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

fn given_key(headers: &HeaderMap, uri: &Uri) -> String {
    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
        let trimmed = auth.trim();
        let bytes = trimmed.as_bytes();
        let bearer = if bytes.len() > 6
            && bytes[..6].eq_ignore_ascii_case(b"bearer")
            && bytes[6].is_ascii_whitespace()
        {
            trimmed[6..].trim()
        } else {
            trimmed
        };
        if !bearer.is_empty() {
            return bearer.to_string();
        }
    }
    if let Some(k) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        let t = k.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if let Some(k) = headers.get("x-goog-api-key").and_then(|v| v.to_str().ok()) {
        let t = k.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    query_param(uri, "key")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn authorize(headers: &HeaderMap, uri: &Uri, require_api_key: bool) -> KeyCheck {
    check_proxy_key(&given_key(headers, uri), require_api_key)
}

fn authorized(headers: &HeaderMap, uri: &Uri, require_api_key: bool) -> Result<(), (u16, String)> {
    match authorize(headers, uri, require_api_key) {
        KeyCheck::Ok { .. } => Ok(()),
        KeyCheck::Err { status, message } => Err((status, message)),
    }
}

fn admin_authorized(headers: &HeaderMap, uri: &Uri) -> Result<(), (u16, String)> {
    match check_proxy_key(&given_key(headers, uri), true) {
        KeyCheck::Ok { .. } => Ok(()),
        KeyCheck::Err { status, message } => Err((status, message)),
    }
}

// ============ SSE Stream Helper ============

struct CancelOnDrop {
    token: CancellationToken,
    armed: bool,
}

impl CancelOnDrop {
    fn new(token: CancellationToken) -> Self {
        Self { token, armed: true }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.token.cancel();
        }
    }
}

struct SseBodyStream {
    rx: mpsc::UnboundedReceiver<Bytes>,
    _guard: CancelOnDrop,
}

impl Stream for SseBodyStream {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx).map(|opt| opt.map(Ok))
    }
}

fn make_sse_response(rx: mpsc::UnboundedReceiver<Bytes>, cancel: CancellationToken) -> Response {
    let stream = SseBodyStream {
        rx,
        _guard: CancelOnDrop::new(cancel),
    };
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream; charset=utf-8")
        .header("cache-control", "no-cache")
        .header("connection", "keep-alive")
        .header("access-control-allow-origin", "*")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

// ============ 对话处理 ============

struct HandleContext {
    protocol: String,
    path: String,
    request: NormalizedRequest,
    headers: HeaderMap,
    cancel: CancellationToken,
    key_id: Option<String>,
    key_name: Option<String>,
    key_value: Option<String>,
    client: Option<String>,
}

fn detect_client(headers: &HeaderMap, key_value: Option<&str>, path: &str) -> Option<String> {
    if path.starts_with("/kiro-ide") {
        return Some("kiroIde".to_string());
    }
    if let Some(kv) = key_value {
        if let Some(target) = crate::store::relay_target_of_key(kv) {
            return Some(target);
        }
        // Check local proxy client key suffix convention (`<key>--<target>`).
        for suffix in [
            "claudeCode",
            "claudeApp",
            "codexApp",
            "codex",
            "cursor",
            "kiroIde",
            "vscode",
            "workbuddy",
            "qoder",
            "zcode",
            "kimi",
            "deepseekApp",
            "deepseek",
        ] {
            if kv.ends_with(&format!("--{suffix}")) || kv.ends_with(&format!("-{suffix}")) {
                return Some(suffix.to_string());
            }
        }
    }
    if let Some(orig) = headers.get("originator").and_then(|v| v.to_str().ok()) {
        let low = orig.to_ascii_lowercase();
        if low.contains("codex") {
            return Some("Codex".to_string());
        }
    }
    if let Some(title) = headers.get("x-title").and_then(|v| v.to_str().ok()) {
        let trimmed = title.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.chars().take(48).collect());
        }
    }
    let ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ua.contains("claude-cli") || ua.contains("claude-code") || ua.contains("claude code") {
        return Some("Claude Code".to_string());
    }
    if ua.contains("codex") {
        return Some("Codex".to_string());
    }
    if ua.contains("cursor") {
        return Some("Cursor".to_string());
    }
    if ua.contains("kiro") {
        return Some("Kiro IDE".to_string());
    }
    if ua.contains("workbuddy") {
        return Some("WorkBuddy".to_string());
    }
    if ua.contains("qoder") {
        return Some("Qoder".to_string());
    }
    if ua.contains("zcode") {
        return Some("ZCode".to_string());
    }
    if ua.contains("kimi") {
        return Some("Kimi Code".to_string());
    }
    if ua.contains("deepseek") || ua.contains("dsh") {
        return Some("DeepSeek Harness".to_string());
    }
    if ua.contains("vscode") || ua.contains("vs code") || ua.contains("copilot") {
        return Some("VS Code".to_string());
    }
    if headers.contains_key("anthropic-beta") || headers.contains_key("anthropic-version") {
        return Some("Anthropic Client".to_string());
    }
    None
}

fn first_user_seed(messages: &[NormMessage]) -> (String, Vec<String>) {
    for msg in messages {
        if msg.role == "user" {
            let images = msg.images.iter().map(|i| i.source.bytes.clone()).collect();
            return (msg.text.clone(), images);
        }
    }
    (String::new(), Vec::new())
}

fn to_server_search_block(
    query: &str,
    results: &[crate::kiro::web_search::WebSearchResult],
) -> ServerSearchBlock {
    ServerSearchBlock {
        id: format!("srvtoolu_{}", Uuid::new_v4().simple()),
        query: query.to_string(),
        results: results
            .iter()
            .map(|r| WebSearchResultBlockItem {
                item_type: "web_search_result",
                title: r.title.clone(),
                url: r.url.clone(),
                encrypted_content: r.snippet.clone().unwrap_or_default(),
                page_age: r.published_date.and_then(|ms| {
                    DateTime::<Utc>::from_timestamp_millis(ms)
                        .map(|dt| dt.format("%B %-d, %Y").to_string())
                }),
            })
            .collect(),
    }
}

async fn handle_server_search(ctx: HandleContext, query: String, cfg: ProxyConfig) -> Response {
    let started_at_ms = now_ms();
    let reply_model = if ctx.request.model.is_empty() {
        cfg.default_model.clone()
    } else {
        ctx.request.model.clone()
    };

    let (entry, tracked) = new_log(ProxyLogEntry {
        id: 0,
        at: 0,
        protocol: "anthropic".to_string(),
        path: ctx.path.clone(),
        stream: ctx.request.stream,
        model: if ctx.request.model.is_empty() {
            "(未指定)".to_string()
        } else {
            ctx.request.model.clone()
        },
        kiro_model: "web_search".to_string(),
        key_name: ctx.key_name.clone(),
        key_value: ctx.key_value.clone(),
        client: ctx.client.clone(),
        session_action: Some("off".to_string()),
        input_types: vec!["text".to_string()],
        state: "pending".to_string(),
        ..Default::default()
    });
    {
        let mut g = state().lock().unwrap();
        g.stats.requests += 1;
    }
    push_status();

    let (block, summary) = match search_with_pool(&query, &cfg).await {
        Ok(results) => {
            let b = to_server_search_block(&query, &results);
            let s = format_search_results(&query, &results);
            (b, s)
        }
        Err(err) => {
            log("warn", &format!("[WebSearch] \"{query}\" 失败：{err}"));
            (
                to_server_search_block(&query, &[]),
                format!("Web search failed: {err}"),
            )
        }
    };

    let lead = format!("I'll search for \"{query}\".");
    let input_tokens = estimate_tokens(&query);
    let output_tokens = estimate_tokens(&format!("{lead}{summary}"));
    let usage = StreamUsage {
        input_tokens,
        output_tokens,
    };

    let response = if ctx.request.stream {
        let (tx_sse, rx_sse) = mpsc::unbounded_channel::<Bytes>();
        let mut w = AnthropicSseState::new(tx_sse, reply_model.clone());
        w.start(input_tokens);
        w.text(&lead);
        w.server_search(&block);
        w.text(&summary);
        w.finish("end_turn", &usage, Some(1));
        make_sse_response(rx_sse, ctx.cancel)
    } else {
        json_response(
            200,
            json!({
                "id": format!("msg_{}", Uuid::new_v4().simple()),
                "type": "message",
                "role": "assistant",
                "model": reply_model,
                "content": [
                    { "type": "text", "text": lead },
                    { "type": "server_tool_use", "id": block.id, "name": "web_search", "input": { "query": query } },
                    { "type": "web_search_tool_result", "tool_use_id": block.id, "content": block.results },
                    { "type": "text", "text": summary }
                ],
                "stop_reason": "end_turn",
                "stop_sequence": null,
                "usage": {
                    "input_tokens": input_tokens,
                    "output_tokens": output_tokens,
                    "server_tool_use": { "web_search_requests": 1 }
                }
            }),
        )
    };

    let duration_ms = now_ms() - started_at_ms;
    if let Some(ref kid) = ctx.key_id {
        record_key_usage(
            kid,
            crate::types::ProxyKeyUsageRecord {
                at: now_ms(),
                model: "web_search".to_string(),
                protocol: "anthropic".to_string(),
                ok: true,
                credits: 0.0,
                input_tokens,
                output_tokens,
                duration_ms,
            },
        );
    }

    {
        let mut g = state().lock().unwrap();
        g.stats.succeeded += 1;
    }
    {
        let mut e = entry.lock().unwrap();
        e.state = "success".to_string();
        e.http_status = Some(200);
        e.attempts = 1;
        e.web_searches = Some(1);
        e.credits = Some(0.0);
        e.input_tokens = Some(input_tokens);
        e.output_tokens = Some(output_tokens);
        e.output_types = vec!["webSearch".to_string(), "text".to_string()];
        e.duration_ms = Some(duration_ms);
    }
    touch_log(&entry, tracked, true);
    push_status();
    if cfg.log_requests {
        log(
            "info",
            &format!(
                "[WebSearch] Claude Code 搜索「{query}」→ {} 条，{duration_ms}ms",
                block.results.len()
            ),
        );
    }
    response
}

fn create_writer(
    protocol: &str,
    tx: mpsc::UnboundedSender<Bytes>,
    reply_model: String,
    origins: Option<HashMap<String, crate::proxy::convert::ToolOrigin>>,
) -> SseWriter {
    match protocol {
        "anthropic" => SseWriter::Anthropic(AnthropicSseState::new(tx, reply_model)),
        "responses" => SseWriter::Responses(ResponsesSseState::new(tx, reply_model, origins)),
        "gemini" => SseWriter::Gemini(GeminiSseState::new(tx, reply_model)),
        _ => SseWriter::OpenAi(OpenAiSseState::new(tx, reply_model)),
    }
}

async fn handle_chat(mut ctx: HandleContext) -> Response {
    let cfg = {
        let mut g = state().lock().unwrap();
        let fresh = get_proxy_config();
        g.config = fresh.clone();
        fresh
    };

    if ctx.protocol == "anthropic" && !cfg.disable_tools {
        if let Some(query) = ctx.request.server_search_query.clone() {
            return handle_server_search(ctx, query, cfg).await;
        }
    }

    let known = cached_model_ids();
    let raw_model = if cfg.model_mode == "force" {
        cfg.default_model.as_str()
    } else {
        ctx.request.model.as_str()
    };
    let mapped = map_proxy_model(
        raw_model,
        &cfg.default_model,
        if known.is_empty() {
            None
        } else {
            Some(known.as_slice())
        },
    );

    let cached_models = get_proxy_models();
    let model_info = cached_models
        .as_ref()
        .and_then(|c| c.models.iter().find(|m| m.model_id == mapped.model_id));

    let effort = resolve_effort(EffortInput {
        model_id: &mapped.model_id,
        schema: model_info.and_then(|m| m.effort.as_ref()),
        requested: ctx.request.effort.as_deref(),
        budget: ctx.request.thinking_budget,
        configured: Some(&cfg.default_effort),
        is_default_model: mapped.model_id == cfg.default_model,
    });
    let request_fields = build_model_request_fields(
        model_info.and_then(|m| m.effort.as_ref()),
        effort.as_deref(),
    );

    if cfg.disable_tools {
        ctx.request.tools.clear();
        ctx.request.web_search_max_uses = None;
        ctx.request.tools_disabled = true;
    } else if cfg.managed_tool_execution {
        static CLIENT_SEARCH_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)(^|[_\-.])web_?search$").unwrap());
        let client_search = ctx
            .request
            .tools
            .iter()
            .any(|t| !t.managed && CLIENT_SEARCH_RE.is_match(&t.name));
        if !client_search && !ctx.request.tools.iter().any(|t| t.managed) {
            ctx.request.tools.push(web_search_tool_spec());
        }
        let client_owns_name = ctx
            .request
            .tools
            .iter()
            .any(|t| !t.managed && t.name == WEB_SEARCH_TOOL);
        ctx.request.web_search_max_uses = if client_owns_name {
            None
        } else {
            Some(MAX_WEB_SEARCH_ROUNDS)
        };
    } else {
        ctx.request.web_search_max_uses = None;
    }

    let restored_searches = restore_search_results(&mut ctx.request.messages);
    if restored_searches > 0 {
        log(
            "debug",
            &format!("[Proxy] 已为历史补回 {restored_searches} 次联网搜索的结果"),
        );
    }

    let (first_user_text, first_user_images) = first_user_seed(&ctx.request.messages);
    let session = resolve_session(
        ctx.request.session_hint.as_deref(),
        &ctx.headers,
        SessionSeed {
            system: &ctx.request.system,
            first_user_text: &first_user_text,
            first_user_images: &first_user_images,
        },
    );
    let session_key = if cfg.session_sticky {
        Some(session.key.clone())
    } else {
        None
    };
    let session_ids = (
        session.conversation_id.clone(),
        session.agent_continuation_id.clone(),
    );
    let prompt_cache = prompt_prefixes(&ctx.request.system, &ctx.request.tools, &ctx.request.messages);

    let payload_limit = payload_limit_bytes(&cfg);
    let built = build_kiro_payload_with_session(
        &ctx.request,
        &mapped.model_id,
        None,
        request_fields.as_ref(),
        Some(payload_limit),
        Some((&session_ids.0, &session_ids.1)),
    );
    let estimated_input_tokens = built.estimated_input_tokens;

    let (entry, tracked) = new_log(ProxyLogEntry {
        id: 0,
        at: 0,
        protocol: ctx.protocol.clone(),
        path: ctx.path.clone(),
        stream: ctx.request.stream,
        model: if ctx.request.model.is_empty() {
            "(未指定)".to_string()
        } else {
            ctx.request.model.clone()
        },
        kiro_model: mapped.model_id.clone(),
        effort: effort.clone(),
        key_name: ctx.key_name.clone(),
        key_value: ctx.key_value.clone(),
        client: ctx.client.clone(),
        session_action: if session_key.is_none() {
            Some("off".to_string())
        } else {
            None
        },
        input_types: input_types_of(&ctx.request.messages),
        state: "pending".to_string(),
        ..Default::default()
    });
    {
        let mut g = state().lock().unwrap();
        g.stats.requests += 1;
    }
    push_status();

    let reply_model = if ctx.request.model.is_empty() {
        mapped.model_id.clone()
    } else {
        ctx.request.model.clone()
    };

    if ctx.request.stream {
        let (tx_resp, rx_resp) = oneshot::channel::<Response>();
        let err_protocol = ctx.protocol.clone();
        let mut pre_guard = CancelOnDrop::new(ctx.cancel.clone());

        spawn(async move {
            run_chat_task(
                ctx,
                cfg,
                mapped.model_id,
                effort,
                request_fields,
                payload_limit,
                built.payload,
                built.tool_name_map,
                estimated_input_tokens,
                reply_model,
                session_key,
                session_ids,
                prompt_cache,
                entry,
                tracked,
                Some(tx_resp),
            )
            .await;
        });

        match rx_resp.await {
            Ok(resp) => {
                pre_guard.disarm();
                resp
            }
            Err(_) => error_response(&err_protocol, 500, "流式任务意外终止"),
        }
    } else {
        run_chat_task(
            ctx,
            cfg,
            mapped.model_id,
            effort,
            request_fields,
            payload_limit,
            built.payload,
            built.tool_name_map,
            estimated_input_tokens,
            reply_model,
            session_key,
            session_ids,
            prompt_cache,
            entry,
            tracked,
            None,
        )
        .await
        .unwrap_or_else(|| json_response(500, json!({ "error": "empty response" })))
    }
}

#[allow(clippy::too_many_arguments)]
#[derive(Default)]
struct AttemptBuffer {
    text: String,
    thinking: String,
    tool_calls: Vec<StreamToolCall>,
    search_calls: Vec<StreamToolCall>,
    events: ProxyStreamEvents,
    first_token_at: Option<i64>,
}

impl AttemptBuffer {
    fn clear(&mut self) {
        self.text.clear();
        self.thinking.clear();
        self.tool_calls.clear();
        self.search_calls.clear();
        self.events = ProxyStreamEvents::default();
        self.first_token_at = None;
    }
}

fn commit_non_stream_attempt(
    staging: &mut AttemptBuffer,
    collected: &mut CollectedResult,
    search_calls: &mut Vec<StreamToolCall>,
    events: &mut ProxyStreamEvents,
) {
    collected.text.push_str(&staging.text);
    collected.thinking.push_str(&staging.thinking);
    collected.tool_calls.append(&mut staging.tool_calls);
    search_calls.append(&mut staging.search_calls);
    events.text += staging.events.text;
    events.thinking += staging.events.thinking;
    events.tool_calls += staging.events.tool_calls;
    events.search_calls += staging.events.search_calls;
    staging.clear();
}

#[derive(Clone)]
struct RoundUsage {
    account: PoolIdentity,
    credits: f64,
    input_tokens: u64,
    output_tokens: u64,
    cache_read: u64,
    cache_write: u64,
    cache_estimated: bool,
    pub(crate) duration_ms: i64,
}

#[derive(Debug, Clone, PartialEq)]
struct AggregatedAccountUsage {
    account_id: String,
    email: String,
    credits: f64,
    input_tokens: u64,
    output_tokens: u64,
    duration_ms: i64,
    failed: bool,
}

fn aggregate_account_usages(
    rounds: &[RoundUsage],
    failed_account: Option<(&str, &str)>,
    total_duration_ms: i64,
) -> Vec<AggregatedAccountUsage> {
    let mut out: Vec<AggregatedAccountUsage> = Vec::new();
    let mut sum_round_durations: i64 = 0;

    for ru in rounds {
        let round_ms = ru.duration_ms.max(0);
        sum_round_durations += round_ms;
        if let Some(existing) = out.iter_mut().find(|u| u.account_id == ru.account.id) {
            existing.email = ru.account.email.clone();
            existing.credits += ru.credits;
            existing.input_tokens += ru.input_tokens;
            existing.output_tokens += ru.output_tokens;
            existing.duration_ms += round_ms;
        } else {
            out.push(AggregatedAccountUsage {
                account_id: ru.account.id.clone(),
                email: ru.account.email.clone(),
                credits: ru.credits,
                input_tokens: ru.input_tokens,
                output_tokens: ru.output_tokens,
                duration_ms: round_ms,
                failed: false,
            });
        }
    }

    if let Some((fail_id, fail_email)) = failed_account {
        let residual = (total_duration_ms - sum_round_durations).max(0);
        if let Some(existing) = out.iter_mut().find(|u| u.account_id == fail_id) {
            existing.email = fail_email.to_string();
            existing.failed = true;
            existing.duration_ms += residual;
        } else {
            out.push(AggregatedAccountUsage {
                account_id: fail_id.to_string(),
                email: fail_email.to_string(),
                credits: 0.0,
                input_tokens: 0,
                output_tokens: 0,
                duration_ms: residual,
                failed: true,
            });
        }
    } else if out.len() == 1 {
        out[0].duration_ms = total_duration_ms.max(0);
    }

    out
}

fn estimate_output_tokens(text: &str, thinking: &str, tool_calls: &[StreamToolCall]) -> u64 {
    estimate_tokens(text)
        + estimate_tokens(thinking)
        + tool_calls
            .iter()
            .map(|call| {
                let s = serde_json::to_string(&Value::Object(call.input.clone()))
                    .unwrap_or_default();
                estimate_tokens(&s)
            })
            .sum::<u64>()
}

fn build_round_usage(
    res: &UpstreamResult,
    kiro_model_id: &str,
    fallback_input_tokens: u64,
    estimated_output_tokens: u64,
    prompt_cache: &PromptPrefixes,
    duration_ms: i64,
) -> RoundUsage {
    let mut input_tokens = if res.input_tokens > 0 {
        res.input_tokens
    } else {
        fallback_input_tokens
    };
    let mut output_tokens = estimated_output_tokens;
    let (cache_read, cache_write, cache_estimated) = if let Some(tu) = res.token_usage {
        let total_in =
            tu.uncached_input_tokens + tu.cache_read_input_tokens + tu.cache_write_input_tokens;
        if total_in > 0 {
            input_tokens = total_in;
        }
        if tu.output_tokens > 0 {
            output_tokens = tu.output_tokens;
        }
        (tu.cache_read_input_tokens, tu.cache_write_input_tokens, false)
    } else {
        let actual_model = res
            .reported_model
            .as_deref()
            .filter(|&m| m != "auto")
            .unwrap_or(kiro_model_id);
        let scope = format!("{}\0{actual_model}", res.account.id);
        let est = meter_prompt_cache(&scope, prompt_cache, input_tokens);
        (est.read_tokens, est.write_tokens, true)
    };
    RoundUsage {
        account: res.account.clone(),
        credits: res.credits,
        input_tokens,
        output_tokens,
        cache_read,
        cache_write,
        cache_estimated,
        duration_ms: duration_ms.max(0),
    }
}

async fn run_chat_task(
    mut ctx: HandleContext,
    cfg: ProxyConfig,
    kiro_model_id: String,
    effort: Option<String>,
    request_fields: Option<Value>,
    payload_limit: usize,
    first_payload: Map<String, Value>,
    first_tool_map: HashMap<String, String>,
    estimated_input_tokens: u64,
    reply_model: String,
    session_key: Option<String>,
    session_ids: (String, String),
    prompt_cache: PromptPrefixes,
    entry: Arc<Mutex<ProxyLogEntry>>,
    tracked: bool,
    tx_resp: Option<oneshot::Sender<Response>>,
) -> Option<Response> {
    let started_at_ms = now_ms();
    let is_stream = tx_resp.is_some();

    let (writer_arc, rx_sse_opt) = if is_stream {
        let (tx_sse, rx_sse) = mpsc::unbounded_channel::<Bytes>();
        let w = create_writer(
            &ctx.protocol,
            tx_sse,
            reply_model.clone(),
            ctx.request.tool_origins.clone(),
        );
        (Some(Arc::new(Mutex::new(w))), Some(rx_sse))
    } else {
        (None, None)
    };
    let stream_tx = Arc::new(Mutex::new((tx_resp, rx_sse_opt)));
    let flushed_flag = Arc::new(AtomicBool::new(false));
    let first_token_at = Arc::new(std::sync::atomic::AtomicI64::new(0));

    let collected = Arc::new(Mutex::new(CollectedResult {
        search_blocks: Vec::new(),
        text: String::new(),
        thinking: String::new(),
        tool_calls: Vec::new(),
        stop_reason: "end_turn".to_string(),
        usage: StreamUsage {
            input_tokens: estimated_input_tokens,
            output_tokens: 0,
        },
    }));
    let events = Arc::new(Mutex::new(ProxyStreamEvents::default()));
    let search_calls = Arc::new(Mutex::new(Vec::<StreamToolCall>::new()));

    // 心跳任务
    let heartbeat_stop = CancellationToken::new();
    if let Some(ref w_arc) = writer_arc {
        let idle_ms = heartbeat_idle_ms(&cfg);
        if idle_ms > 0 {
            let w_clone = w_arc.clone();
            let hb_stop = heartbeat_stop.clone();
            let req_cancel = ctx.cancel.clone();
            let tick_ms = ((idle_ms as u64) / 3).max(1_000);
            spawn(async move {
                let mut interval =
                    tokio::time::interval(std::time::Duration::from_millis(tick_ms));
                interval.tick().await;
                loop {
                    tokio::select! {
                        _ = hb_stop.cancelled() => break,
                        _ = req_cancel.cancelled() => break,
                        _ = interval.tick() => {
                            let mut w = w_clone.lock().unwrap();
                            w.heartbeat(idle_ms);
                        }
                    }
                }
            });
        }
    }

    let ensure_stream_started = |writer_opt: &Option<Arc<Mutex<SseWriter>>>,
                                 stream_slot: &Arc<
        Mutex<(
            Option<oneshot::Sender<Response>>,
            Option<mpsc::UnboundedReceiver<Bytes>>,
        )>,
    >,
                                 flushed: &Arc<AtomicBool>,
                                 cancel: &CancellationToken| {
        let Some(ref w_arc) = writer_opt else {
            return;
        };
        let mut w = w_arc.lock().unwrap();
        if w.flushed() {
            return;
        }
        w.start(estimated_input_tokens);
        flushed.store(true, Ordering::SeqCst);
        let mut slot = stream_slot.lock().unwrap();
        if let (Some(tx_r), Some(rx_s)) = (slot.0.take(), slot.1.take()) {
            let _ = tx_r.send(make_sse_response(rx_s, cancel.clone()));
        }
    };

    let mut search_rounds = 0usize;
    let mut searches_done = 0usize;

    let is_managed_search = |name: &str| -> bool {
        ctx.request.web_search_max_uses.is_some() && name == WEB_SEARCH_TOOL
    };

    let mut round_usages: Vec<RoundUsage> = Vec::new();
    let mut total_attempts: u32 = 0;
    let mut all_retries: Vec<String> = Vec::new();
    let mut total_tool_calls: u64 = 0;

    let result_or_err: Result<UpstreamResult, UpstreamError> = 'outer: {
        let is_non_stream = writer_arc.is_none();

        // 首轮请求
        let first_round_started = now_ms();
        let first_res = {
                let staging = Arc::new(Mutex::new(AttemptBuffer::default()));
                let staging_text = staging.clone();
                let staging_thinking = staging.clone();
                let staging_tool = staging.clone();
                let staging_reset = staging.clone();
                let (before_text_len, before_thinking_len, before_tc_len) = {
                    let c = collected.lock().unwrap();
                    (c.text.len(), c.thinking.len(), c.tool_calls.len())
                };

                let mut on_text_cb = |delta: &str| {
                    if is_non_stream {
                        let mut st = staging_text.lock().unwrap();
                        if st.first_token_at.is_none() {
                            st.first_token_at = Some(now_ms());
                        }
                        st.text.push_str(delta);
                        st.events.text += 1;
                        return;
                    }
                    if first_token_at.load(Ordering::SeqCst) == 0 {
                        let now = now_ms();
                        if first_token_at
                            .compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok()
                        {
                            let mut e = entry.lock().unwrap();
                            e.first_token_ms = Some(now - started_at_ms);
                            e.state = "streaming".to_string();
                        }
                    }
                    {
                        collected.lock().unwrap().text.push_str(delta);
                    }
                    {
                        events.lock().unwrap().text += 1;
                    }
                    {
                        let ev_snap = events.lock().unwrap().clone();
                        let mut e = entry.lock().unwrap();
                        mark_output(&mut e, "text");
                        e.stream_events = Some(ev_snap);
                    }
                    ensure_stream_started(
                        &writer_arc,
                        &stream_tx,
                        &flushed_flag,
                        &ctx.cancel,
                    );
                    if let Some(ref w_arc) = writer_arc {
                        w_arc.lock().unwrap().text(delta);
                    }
                    touch_log(&entry, tracked, false);
                };
                let mut on_thinking_cb = |delta: &str| {
                    if is_non_stream {
                        let mut st = staging_thinking.lock().unwrap();
                        if st.first_token_at.is_none() {
                            st.first_token_at = Some(now_ms());
                        }
                        st.thinking.push_str(delta);
                        st.events.thinking += 1;
                        return;
                    }
                    if first_token_at.load(Ordering::SeqCst) == 0 {
                        let now = now_ms();
                        if first_token_at
                            .compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok()
                        {
                            let mut e = entry.lock().unwrap();
                            e.first_token_ms = Some(now - started_at_ms);
                            e.state = "streaming".to_string();
                        }
                    }
                    {
                        collected.lock().unwrap().thinking.push_str(delta);
                    }
                    {
                        events.lock().unwrap().thinking += 1;
                    }
                    {
                        let ev_snap = events.lock().unwrap().clone();
                        let mut e = entry.lock().unwrap();
                        mark_output(&mut e, "thinking");
                        e.stream_events = Some(ev_snap);
                    }
                    ensure_stream_started(
                        &writer_arc,
                        &stream_tx,
                        &flushed_flag,
                        &ctx.cancel,
                    );
                    if ctx.request.thinking {
                        if let Some(ref w_arc) = writer_arc {
                            w_arc.lock().unwrap().thinking(delta);
                        }
                    }
                    touch_log(&entry, tracked, false);
                };
                let mut on_tool_call_cb = |call: StreamToolCall| {
                    if is_non_stream {
                        let mut st = staging_tool.lock().unwrap();
                        if st.first_token_at.is_none() {
                            st.first_token_at = Some(now_ms());
                        }
                        if is_managed_search(&call.name) {
                            st.events.search_calls += 1;
                            st.search_calls.push(call);
                        } else {
                            st.tool_calls.push(call);
                            st.events.tool_calls += 1;
                        }
                        return;
                    }
                    if first_token_at.load(Ordering::SeqCst) == 0 {
                        let now = now_ms();
                        if first_token_at
                            .compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok()
                        {
                            let mut e = entry.lock().unwrap();
                            e.first_token_ms = Some(now - started_at_ms);
                            e.state = "streaming".to_string();
                        }
                    }
                    if is_managed_search(&call.name) {
                        let mut st = staging_tool.lock().unwrap();
                        st.events.search_calls += 1;
                        st.search_calls.push(call);
                        return;
                    }
                    {
                        collected.lock().unwrap().tool_calls.push(call.clone());
                    }
                    {
                        events.lock().unwrap().tool_calls += 1;
                    }
                    {
                        let ev_snap = events.lock().unwrap().clone();
                        let mut e = entry.lock().unwrap();
                        mark_output(&mut e, "toolUse");
                        e.stream_events = Some(ev_snap);
                    }
                    ensure_stream_started(
                        &writer_arc,
                        &stream_tx,
                        &flushed_flag,
                        &ctx.cancel,
                    );
                    if let Some(ref w_arc) = writer_arc {
                        w_arc.lock().unwrap().tool_call(&call);
                    }
                    touch_log(&entry, tracked, false);
                };

                let mut on_attempt_cb = |account: &PoolIdentity, attempt: u32| {
                    {
                        let mut e = entry.lock().unwrap();
                        e.account_id = Some(account.id.clone());
                        e.account_email = Some(account.email.clone());
                        e.attempts = attempt;
                    }
                    touch_log(&entry, tracked, true);
                };
                let mut on_reset_cb = || {
                    staging_reset.lock().unwrap().clear();
                };
                let mut on_timing_cb = |phase: &'static str| {
                    if first_token_at.load(Ordering::SeqCst) != 0 {
                        return;
                    }
                    let ms = now_ms() - started_at_ms;
                    let mut e = entry.lock().unwrap();
                    if phase == "prepared" {
                        e.prepare_ms = Some(ms);
                    } else {
                        e.upstream_headers_ms = Some(ms);
                    }
                };
                let mut on_req_bytes_cb = |bytes: usize| {
                    entry.lock().unwrap().request_bytes = Some(bytes);
                };
                let mut on_endpoint_cb = |host: &str| {
                    entry.lock().unwrap().endpoint = Some(host.to_string());
                };
                let flushed_clone = flushed_flag.clone();
                let can_retry_fn = move || !flushed_clone.load(Ordering::SeqCst);

                let mut opts = CallOptions {
                    payload: first_payload,
                    model_id: kiro_model_id.clone(),
                    tool_name_map: first_tool_map,
                    endpoint: cfg.endpoint.clone(),
                    pool: pool_options_from(&cfg),
                    session_key: session_key.as_deref(),
                    retry_enabled: cfg.retry_enabled,
                    max_retries: cfg.max_retries,
                    retry_delay_ms: cfg.retry_delay_ms,
                    cancel: Some(ctx.cancel.clone()),
                    can_retry: &can_retry_fn,
                    on_attempt: Some(&mut on_attempt_cb),
                    on_reset_attempt: Some(&mut on_reset_cb),
                    on_timing: Some(&mut on_timing_cb),
                    on_request_bytes: Some(&mut on_req_bytes_cb),
                    on_endpoint: Some(&mut on_endpoint_cb),
                };
                let mut cbs = UpstreamCallbacks {
                    on_text: &mut on_text_cb,
                    on_thinking: &mut on_thinking_cb,
                    on_tool_call: &mut on_tool_call_cb,
                };
                let res = call_upstream(&mut opts, &mut cbs).await;
                drop(opts);
                drop(cbs);
                res.map(|r| {
                    let round_duration_ms = (now_ms() - first_round_started).max(0);
                    let round_output_est = if is_non_stream {
                        let (est, attempt_ft, had_text, had_thinking, had_tool, ev_snap) = {
                            let mut st = staging.lock().unwrap();
                            let est = estimate_output_tokens(&st.text, &st.thinking, &st.tool_calls);
                            let attempt_ft = st.first_token_at;
                            let had_text = !st.text.is_empty();
                            let had_thinking = !st.thinking.is_empty();
                            let had_tool = !st.tool_calls.is_empty();
                            let mut c = collected.lock().unwrap();
                            let mut sc = search_calls.lock().unwrap();
                            let mut ev = events.lock().unwrap();
                            commit_non_stream_attempt(&mut st, &mut c, &mut sc, &mut ev);
                            (est, attempt_ft, had_text, had_thinking, had_tool, ev.clone())
                        };
                        {
                            let mut e = entry.lock().unwrap();
                            if let Some(ft) = attempt_ft {
                                if first_token_at
                                    .compare_exchange(0, ft, Ordering::SeqCst, Ordering::SeqCst)
                                    .is_ok()
                                {
                                    e.first_token_ms = Some((ft - started_at_ms).max(0));
                                }
                            }
                            if had_text {
                                mark_output(&mut e, "text");
                            }
                            if had_thinking {
                                mark_output(&mut e, "thinking");
                            }
                            if had_tool {
                                mark_output(&mut e, "toolUse");
                            }
                            e.stream_events = Some(ev_snap);
                        }
                        touch_log(&entry, tracked, false);
                        est
                    } else {
                        let (staged_searches, ev_snap) = {
                            let mut st = staging.lock().unwrap();
                            let had_searches =
                                !st.search_calls.is_empty() || st.events.search_calls > 0;
                            let mut ev = events.lock().unwrap();
                            if had_searches {
                                search_calls.lock().unwrap().append(&mut st.search_calls);
                                ev.search_calls += st.events.search_calls;
                            }
                            st.clear();
                            (had_searches, ev.clone())
                        };
                        if staged_searches {
                            {
                                let mut e = entry.lock().unwrap();
                                e.stream_events = Some(ev_snap);
                            }
                            touch_log(&entry, tracked, false);
                        }
                        let c = collected.lock().unwrap();
                        estimate_output_tokens(
                            &c.text[before_text_len..],
                            &c.thinking[before_thinking_len..],
                            &c.tool_calls[before_tc_len..],
                        )
                    };
                    (r, round_output_est, round_duration_ms)
                })
            };

            let (first_upstream, first_out_est, first_duration_ms) = match first_res {
                Ok(triple) => triple,
                Err(e) => break 'outer Err(e),
            };
            total_attempts += first_upstream.attempts;
            all_retries.extend(first_upstream.retries.iter().cloned());
            total_tool_calls += first_upstream.tool_calls;
            round_usages.push(build_round_usage(
                &first_upstream,
                &kiro_model_id,
                estimated_input_tokens,
                first_out_est,
                &prompt_cache,
                first_duration_ms,
            ));
            let mut latest_res = first_upstream;

            // 搜索循环
            let max_uses = ctx.request.web_search_max_uses.unwrap_or(0);
            loop {
                let has_client_tools = !collected.lock().unwrap().tool_calls.is_empty();
                let pending_round: Vec<StreamToolCall> = {
                    let mut sc = search_calls.lock().unwrap();
                    if sc.is_empty() || has_client_tools || search_rounds >= max_uses {
                        break;
                    }
                    std::mem::take(&mut *sc)
                };

                search_rounds += 1;
                let mut tool_uses: Vec<NormToolUse> = Vec::new();
                let mut tool_results: Vec<NormToolResult> = Vec::new();

                for call in pending_round {
                    let query = call
                        .input
                        .get("query")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    tool_uses.push(NormToolUse {
                        tool_use_id: call.tool_use_id.clone(),
                        name: WEB_SEARCH_TOOL.to_string(),
                        input: call.input.clone(),
                    });

                    let (text, ok) = match search_with_pool(&query, &cfg).await {
                        Ok(results) => {
                            searches_done += 1;
                            let formatted = format_search_results(&query, &results);
                            remember_search(&query, &formatted);

                            if ctx.protocol == "anthropic" && ctx.request.server_search {
                                let block = to_server_search_block(&query, &results);
                                if writer_arc.is_some() {
                                    ensure_stream_started(
                                        &writer_arc,
                                        &stream_tx,
                                        &flushed_flag,
                                        &ctx.cancel,
                                    );
                                    if let Some(ref w_arc) = writer_arc {
                                        if let SseWriter::Anthropic(ref mut aw) =
                                            *w_arc.lock().unwrap()
                                        {
                                            aw.server_search(&block);
                                        }
                                    }
                                } else {
                                    collected.lock().unwrap().search_blocks.push(block);
                                }
                            } else if matches!(
                                writer_arc
                                    .as_ref()
                                    .map(|w| matches!(*w.lock().unwrap(), SseWriter::Responses(_))),
                                Some(true)
                            ) {
                                ensure_stream_started(
                                    &writer_arc,
                                    &stream_tx,
                                    &flushed_flag,
                                    &ctx.cancel,
                                );
                                if let Some(ref w_arc) = writer_arc {
                                    if let SseWriter::Responses(ref mut rw) =
                                        *w_arc.lock().unwrap()
                                    {
                                        rw.web_search_call(&query);
                                    }
                                }
                            } else {
                                let need_leading_newlines = {
                                    let c = collected.lock().unwrap();
                                    !c.text.is_empty() && !c.text.ends_with('\n')
                                };
                                let marker = format!(
                                    "{}{}\n\n",
                                    if need_leading_newlines { "\n\n" } else { "" },
                                    search_marker(&query)
                                );
                                collected.lock().unwrap().text.push_str(&marker);
                                {
                                    let mut e = entry.lock().unwrap();
                                    mark_output(&mut e, "text");
                                }
                                ensure_stream_started(
                                    &writer_arc,
                                    &stream_tx,
                                    &flushed_flag,
                                    &ctx.cancel,
                                );
                                if let Some(ref w_arc) = writer_arc {
                                    w_arc.lock().unwrap().text(&marker);
                                }
                            }
                            (formatted, true)
                        }
                        Err(err) => {
                            log("warn", &format!("[Proxy] 联网搜索失败：{err}"));
                            (format!("Web search failed: {err}"), false)
                        }
                    };

                    tool_results.push(NormToolResult {
                        tool_use_id: call.tool_use_id,
                        content: vec![NormToolResultContent { text }],
                        status: if ok {
                            "success".to_string()
                        } else {
                            "error".to_string()
                        },
                    });
                }

                let cur_text = collected.lock().unwrap().text.clone();
                ctx.request.messages.push(NormMessage {
                    role: "assistant".to_string(),
                    text: cur_text,
                    images: Vec::new(),
                    tool_uses,
                    tool_results: Vec::new(),
                });
                ctx.request.messages.push(NormMessage {
                    role: "user".to_string(),
                    text: String::new(),
                    images: Vec::new(),
                    tool_uses: Vec::new(),
                    tool_results,
                });

                let round_prompt_cache =
                    prompt_prefixes(&ctx.request.system, &ctx.request.tools, &ctx.request.messages);
                let next_built = build_kiro_payload_with_session(
                    &ctx.request,
                    &kiro_model_id,
                    None,
                    request_fields.as_ref(),
                    Some(payload_limit),
                    Some((&session_ids.0, &session_ids.1)),
                );
                let round_estimated_in = next_built.estimated_input_tokens;
                let attempts_before = total_attempts;

                let round_started = now_ms();
                let round_res = {
                    let staging = Arc::new(Mutex::new(AttemptBuffer::default()));
                    let staging_text = staging.clone();
                    let staging_thinking = staging.clone();
                    let staging_tool = staging.clone();
                    let staging_reset = staging.clone();
                    let (before_text_len, before_thinking_len, before_tc_len) = {
                        let c = collected.lock().unwrap();
                        (c.text.len(), c.thinking.len(), c.tool_calls.len())
                    };

                    let mut on_text_cb = |delta: &str| {
                        if is_non_stream {
                            let mut st = staging_text.lock().unwrap();
                            if st.first_token_at.is_none() {
                                st.first_token_at = Some(now_ms());
                            }
                            st.text.push_str(delta);
                            st.events.text += 1;
                            return;
                        }
                        if first_token_at.load(Ordering::SeqCst) == 0 {
                            let now = now_ms();
                            if first_token_at
                                .compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst)
                                .is_ok()
                            {
                                let mut e = entry.lock().unwrap();
                                e.first_token_ms = Some(now - started_at_ms);
                                e.state = "streaming".to_string();
                            }
                        }
                        {
                            collected.lock().unwrap().text.push_str(delta);
                        }
                        {
                            events.lock().unwrap().text += 1;
                        }
                        {
                            let ev_snap = events.lock().unwrap().clone();
                            let mut e = entry.lock().unwrap();
                            mark_output(&mut e, "text");
                            e.stream_events = Some(ev_snap);
                        }
                        ensure_stream_started(
                            &writer_arc,
                            &stream_tx,
                            &flushed_flag,
                            &ctx.cancel,
                        );
                        if let Some(ref w_arc) = writer_arc {
                            w_arc.lock().unwrap().text(delta);
                        }
                        touch_log(&entry, tracked, false);
                    };
                    let mut on_thinking_cb = |delta: &str| {
                        if is_non_stream {
                            let mut st = staging_thinking.lock().unwrap();
                            if st.first_token_at.is_none() {
                                st.first_token_at = Some(now_ms());
                            }
                            st.thinking.push_str(delta);
                            st.events.thinking += 1;
                            return;
                        }
                        if first_token_at.load(Ordering::SeqCst) == 0 {
                            let now = now_ms();
                            if first_token_at
                                .compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst)
                                .is_ok()
                            {
                                let mut e = entry.lock().unwrap();
                                e.first_token_ms = Some(now - started_at_ms);
                                e.state = "streaming".to_string();
                            }
                        }
                        {
                            collected.lock().unwrap().thinking.push_str(delta);
                        }
                        {
                            events.lock().unwrap().thinking += 1;
                        }
                        {
                            let ev_snap = events.lock().unwrap().clone();
                            let mut e = entry.lock().unwrap();
                            mark_output(&mut e, "thinking");
                            e.stream_events = Some(ev_snap);
                        }
                        ensure_stream_started(
                            &writer_arc,
                            &stream_tx,
                            &flushed_flag,
                            &ctx.cancel,
                        );
                        if ctx.request.thinking {
                            if let Some(ref w_arc) = writer_arc {
                                w_arc.lock().unwrap().thinking(delta);
                            }
                        }
                        touch_log(&entry, tracked, false);
                    };
                    let mut on_tool_call_cb = |call: StreamToolCall| {
                        if is_non_stream {
                            let mut st = staging_tool.lock().unwrap();
                            if st.first_token_at.is_none() {
                                st.first_token_at = Some(now_ms());
                            }
                            if is_managed_search(&call.name) {
                                st.events.search_calls += 1;
                                st.search_calls.push(call);
                            } else {
                                st.tool_calls.push(call);
                                st.events.tool_calls += 1;
                            }
                            return;
                        }
                        if first_token_at.load(Ordering::SeqCst) == 0 {
                            let now = now_ms();
                            if first_token_at
                                .compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst)
                                .is_ok()
                            {
                                let mut e = entry.lock().unwrap();
                                e.first_token_ms = Some(now - started_at_ms);
                                e.state = "streaming".to_string();
                            }
                        }
                        if is_managed_search(&call.name) {
                            let mut st = staging_tool.lock().unwrap();
                            st.events.search_calls += 1;
                            st.search_calls.push(call);
                            return;
                        }
                        {
                            collected.lock().unwrap().tool_calls.push(call.clone());
                        }
                        {
                            events.lock().unwrap().tool_calls += 1;
                        }
                        {
                            let ev_snap = events.lock().unwrap().clone();
                            let mut e = entry.lock().unwrap();
                            mark_output(&mut e, "toolUse");
                            e.stream_events = Some(ev_snap);
                        }
                        ensure_stream_started(
                            &writer_arc,
                            &stream_tx,
                            &flushed_flag,
                            &ctx.cancel,
                        );
                        if let Some(ref w_arc) = writer_arc {
                            w_arc.lock().unwrap().tool_call(&call);
                        }
                        touch_log(&entry, tracked, false);
                    };
                    let mut on_attempt_cb = |account: &PoolIdentity, attempt: u32| {
                        {
                            let mut e = entry.lock().unwrap();
                            e.account_id = Some(account.id.clone());
                            e.account_email = Some(account.email.clone());
                            e.attempts = attempts_before + attempt;
                        }
                        touch_log(&entry, tracked, true);
                    };
                    let mut on_reset_cb = || {
                        staging_reset.lock().unwrap().clear();
                    };
                    let flushed_clone = flushed_flag.clone();
                    let can_retry_fn = move || !flushed_clone.load(Ordering::SeqCst);

                    let mut opts = CallOptions {
                        payload: next_built.payload,
                        model_id: kiro_model_id.clone(),
                        tool_name_map: next_built.tool_name_map,
                        endpoint: cfg.endpoint.clone(),
                        pool: pool_options_from(&cfg),
                        session_key: session_key.as_deref(),
                        retry_enabled: cfg.retry_enabled,
                        max_retries: cfg.max_retries,
                        retry_delay_ms: cfg.retry_delay_ms,
                        cancel: Some(ctx.cancel.clone()),
                        can_retry: &can_retry_fn,
                        on_attempt: Some(&mut on_attempt_cb),
                        on_reset_attempt: Some(&mut on_reset_cb),
                        on_timing: None,
                        on_request_bytes: None,
                        on_endpoint: None,
                    };
                    let mut cbs = UpstreamCallbacks {
                        on_text: &mut on_text_cb,
                        on_thinking: &mut on_thinking_cb,
                        on_tool_call: &mut on_tool_call_cb,
                    };
                    let res = call_upstream(&mut opts, &mut cbs).await;
                    drop(opts);
                    drop(cbs);
                    res.map(|r| {
                        let round_duration_ms = (now_ms() - round_started).max(0);
                        let round_output_est = if is_non_stream {
                            let (est, attempt_ft, had_text, had_thinking, had_tool, ev_snap) = {
                                let mut st = staging.lock().unwrap();
                                let est =
                                    estimate_output_tokens(&st.text, &st.thinking, &st.tool_calls);
                                let attempt_ft = st.first_token_at;
                                let had_text = !st.text.is_empty();
                                let had_thinking = !st.thinking.is_empty();
                                let had_tool = !st.tool_calls.is_empty();
                                let mut c = collected.lock().unwrap();
                                let mut sc = search_calls.lock().unwrap();
                                let mut ev = events.lock().unwrap();
                                commit_non_stream_attempt(&mut st, &mut c, &mut sc, &mut ev);
                                (est, attempt_ft, had_text, had_thinking, had_tool, ev.clone())
                            };
                            {
                                let mut e = entry.lock().unwrap();
                                if let Some(ft) = attempt_ft {
                                    if first_token_at
                                        .compare_exchange(0, ft, Ordering::SeqCst, Ordering::SeqCst)
                                        .is_ok()
                                    {
                                        e.first_token_ms = Some((ft - started_at_ms).max(0));
                                    }
                                }
                                if had_text {
                                    mark_output(&mut e, "text");
                                }
                                if had_thinking {
                                    mark_output(&mut e, "thinking");
                                }
                                if had_tool {
                                    mark_output(&mut e, "toolUse");
                                }
                                e.stream_events = Some(ev_snap);
                            }
                            touch_log(&entry, tracked, false);
                            est
                        } else {
                            let (staged_searches, ev_snap) = {
                                let mut st = staging.lock().unwrap();
                                let had_searches =
                                    !st.search_calls.is_empty() || st.events.search_calls > 0;
                                let mut ev = events.lock().unwrap();
                                if had_searches {
                                    search_calls.lock().unwrap().append(&mut st.search_calls);
                                    ev.search_calls += st.events.search_calls;
                                }
                                st.clear();
                                (had_searches, ev.clone())
                            };
                            if staged_searches {
                                {
                                    let mut e = entry.lock().unwrap();
                                    e.stream_events = Some(ev_snap);
                                }
                                touch_log(&entry, tracked, false);
                            }
                            let c = collected.lock().unwrap();
                            estimate_output_tokens(
                                &c.text[before_text_len..],
                                &c.thinking[before_thinking_len..],
                                &c.tool_calls[before_tc_len..],
                            )
                        };
                        (r, round_output_est, round_duration_ms)
                    })
                };

                let (round_upstream, round_out_est, round_duration_ms) = match round_res {
                    Ok(triple) => triple,
                    Err(e) => break 'outer Err(e),
                };
                total_attempts += round_upstream.attempts;
                all_retries.extend(round_upstream.retries.iter().cloned());
                total_tool_calls += round_upstream.tool_calls;
                round_usages.push(build_round_usage(
                    &round_upstream,
                    &kiro_model_id,
                    round_estimated_in,
                    round_out_est,
                    &round_prompt_cache,
                    round_duration_ms,
                ));
                latest_res = round_upstream;
            }

            Ok(latest_res)
        };

    heartbeat_stop.cancel();

    let log_stream_summary = |ok: bool| {
        if !cfg.log_stream_events {
            return;
        }
        let ev = events.lock().unwrap().clone();
        let e = entry.lock().unwrap();
        let prep = e
            .prepare_ms
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string());
        let hdr = e
            .upstream_headers_ms
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string());
        let ft = e
            .first_token_ms
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string());
        let req_kb = e
            .request_bytes
            .map(|b| ((b as f64 / 1024.0).round() as usize).to_string())
            .unwrap_or_else(|| "-".to_string());
        let up_model = e.upstream_model.as_deref().unwrap_or("无");
        log(
            "info",
            &format!(
                "[Proxy/Stream] {} {} {} 文本块 {} · 推理块 {} · 工具调用 {} · 托管搜索 {} · 账号就绪 @{}ms · 上游响应头 @{}ms · 首字 @{}ms · 请求体 {}KB · 上游回报模型 {}",
                ctx.path,
                kiro_model_id,
                if ok { "完成" } else { "失败" },
                ev.text,
                ev.thinking,
                ev.tool_calls,
                ev.search_calls,
                prep,
                hdr,
                ft,
                req_kb,
                up_model
            ),
        );
    };

    match result_or_err {
        Ok(result) => {
            if searches_done > 0 {
                let mut e = entry.lock().unwrap();
                e.web_searches = Some(searches_done as u64);
                mark_output(&mut e, "webSearch");
                log(
                    "info",
                    &format!("[Proxy] 本次请求执行了 {searches_done} 次联网搜索（{search_rounds} 轮）"),
                );
            }

            let total_credits: f64 = round_usages.iter().map(|r| r.credits).sum();
            let total_input_tokens: u64 = round_usages.iter().map(|r| r.input_tokens).sum();
            let total_output_tokens: u64 = round_usages.iter().map(|r| r.output_tokens).sum();
            let total_cache_read: u64 = round_usages.iter().map(|r| r.cache_read).sum();
            let total_cache_write: u64 = round_usages.iter().map(|r| r.cache_write).sum();
            let cache_estimated = round_usages.iter().any(|r| r.cache_estimated);

            let mut final_collected = collected.lock().unwrap().clone();
            final_collected.stop_reason =
                normalize_stop_reason(&result.stop_reason, !final_collected.tool_calls.is_empty());
            final_collected.usage.input_tokens = total_input_tokens;
            final_collected.usage.output_tokens = total_output_tokens;

            let out_resp = if writer_arc.is_some() {
                ensure_stream_started(
                    &writer_arc,
                    &stream_tx,
                    &flushed_flag,
                    &ctx.cancel,
                );
                if let Some(ref w_arc) = writer_arc {
                    let ws_reqs = if ctx.protocol == "anthropic" && ctx.request.server_search {
                        Some(searches_done)
                    } else {
                        None
                    };
                    w_arc.lock().unwrap().finish(
                        &final_collected.stop_reason,
                        &final_collected.usage,
                        ws_reqs,
                    );
                }
                None
            } else {
                let body = match ctx.protocol.as_str() {
                    "anthropic" => build_anthropic_response(&reply_model, &final_collected),
                    "responses" => build_responses_response(
                        &reply_model,
                        &final_collected,
                        ctx.request.tool_origins.as_ref(),
                    ),
                    "gemini" => build_gemini_response(&reply_model, &final_collected),
                    _ => build_open_ai_response(&reply_model, &final_collected),
                };
                Some(json_response(200, body))
            };

            let duration_ms = now_ms() - started_at_ms;
            {
                let mut g = state().lock().unwrap();
                g.stats.succeeded += 1;
                g.stats.credits += total_credits;
                g.stats.input_tokens += total_input_tokens;
                g.stats.output_tokens += total_output_tokens;
                g.stats.cache_read_tokens += total_cache_read;
                g.stats.cache_creation_tokens += total_cache_write;
            }
            for au in aggregate_account_usages(&round_usages, None, duration_ms) {
                record_usage(
                    &au.account_id,
                    &au.email,
                    au.credits,
                    au.failed,
                    au.input_tokens,
                    au.output_tokens,
                    au.duration_ms,
                );
            }
            if let Some(ref kid) = ctx.key_id {
                record_key_usage(
                    kid,
                    crate::types::ProxyKeyUsageRecord {
                        at: now_ms(),
                        model: kiro_model_id.clone(),
                        protocol: ctx.protocol.clone(),
                        ok: true,
                        credits: total_credits,
                        input_tokens: total_input_tokens,
                        output_tokens: total_output_tokens,
                        duration_ms,
                    },
                );
            }

            {
                let ev_snap = events.lock().unwrap().clone();
                let mut e = entry.lock().unwrap();
                e.state = "success".to_string();
                e.http_status = Some(200);
                e.attempts = total_attempts;
                e.retries = all_retries;
                e.credits = Some(total_credits);
                e.input_tokens = Some(total_input_tokens);
                e.output_tokens = Some(total_output_tokens);
                e.cache_read_tokens = Some(total_cache_read);
                e.cache_write_tokens = Some(total_cache_write);
                e.cache_estimated = Some(cache_estimated);
                e.session_action = Some(result.sticky.to_string());
                e.client = ctx.client.clone();
                e.tool_calls = Some(total_tool_calls);
                e.upstream_model = result.reported_model;
                e.duration_ms = Some(duration_ms);
                e.stream_events = Some(ev_snap);
            }
            touch_log(&entry, tracked, true);
            push_status();
            if cfg.log_requests {
                let eff_label = effort
                    .as_deref()
                    .map(|s| format!(" · {s}"))
                    .unwrap_or_default();
                log(
                    "info",
                    &format!(
                        "[Proxy] {} {}{} {} {}ms 积分 {:.4}",
                        ctx.path,
                        kiro_model_id,
                        eff_label,
                        result.account.email,
                        duration_ms,
                        total_credits
                    ),
                );
            }
            log_stream_summary(true);
            out_resp
        }
        Err(err) => {
            let status = err.status.unwrap_or(500);
            let message = err.message;
            let duration_ms = now_ms() - started_at_ms;

            let has_confirmed = !round_usages.is_empty();
            let prior_credits: f64 = round_usages.iter().map(|r| r.credits).sum();
            let prior_in: u64 = round_usages.iter().map(|r| r.input_tokens).sum();
            let prior_out: u64 = round_usages.iter().map(|r| r.output_tokens).sum();
            let prior_cache_read: u64 = round_usages.iter().map(|r| r.cache_read).sum();
            let prior_cache_write: u64 = round_usages.iter().map(|r| r.cache_write).sum();
            let prior_cache_est = round_usages.iter().any(|r| r.cache_estimated);

            {
                let mut g = state().lock().unwrap();
                g.stats.failed += 1;
                if has_confirmed {
                    g.stats.credits += prior_credits;
                    g.stats.input_tokens += prior_in;
                    g.stats.output_tokens += prior_out;
                    g.stats.cache_read_tokens += prior_cache_read;
                    g.stats.cache_creation_tokens += prior_cache_write;
                }
            }
            if status != 499 || has_confirmed {
                if let Some(ref kid) = ctx.key_id {
                    record_key_usage(
                        kid,
                        crate::types::ProxyKeyUsageRecord {
                            at: now_ms(),
                            model: kiro_model_id.clone(),
                            protocol: ctx.protocol.clone(),
                            ok: false,
                            credits: prior_credits,
                            input_tokens: prior_in,
                            output_tokens: prior_out,
                            duration_ms,
                        },
                    );
                }
            }
            let (acc_id, acc_email) = {
                let e = entry.lock().unwrap();
                (e.account_id.clone(), e.account_email.clone())
            };
            let failed_acc = if status == 499 {
                None
            } else {
                acc_id.as_deref().zip(acc_email.as_deref())
            };
            for au in aggregate_account_usages(&round_usages, failed_acc, duration_ms) {
                record_usage(
                    &au.account_id,
                    &au.email,
                    au.credits,
                    au.failed,
                    au.input_tokens,
                    au.output_tokens,
                    au.duration_ms,
                );
            }
            if status != 499 {
                log("warn", &format!("[Proxy] {} 失败：{message}", ctx.path));
            }

            {
                let mut e = entry.lock().unwrap();
                e.state = "error".to_string();
                e.error = Some(message.clone());
                e.http_status = Some(status);
                e.duration_ms = Some(duration_ms);
                if has_confirmed {
                    e.credits = Some(prior_credits);
                    e.input_tokens = Some(prior_in);
                    e.output_tokens = Some(prior_out);
                    e.cache_read_tokens = Some(prior_cache_read);
                    e.cache_write_tokens = Some(prior_cache_write);
                    e.cache_estimated = Some(prior_cache_est);
                    if searches_done > 0 {
                        e.web_searches = Some(searches_done as u64);
                    }
                    e.attempts = e.attempts.max(total_attempts);
                    if !all_retries.is_empty() {
                        e.retries = all_retries;
                    }
                    e.tool_calls = Some(total_tool_calls);
                }
                e.stream_events = Some(events.lock().unwrap().clone());
            }
            touch_log(&entry, tracked, true);
            push_status();
            log_stream_summary(false);

            if let Some(ref w_arc) = writer_arc {
                if flushed_flag.load(Ordering::SeqCst) {
                    w_arc.lock().unwrap().error(&message, Some(status));
                    return None;
                }
                if ctx.protocol == "responses" {
                    ensure_stream_started(
                        &writer_arc,
                        &stream_tx,
                        &flushed_flag,
                        &ctx.cancel,
                    );
                    w_arc.lock().unwrap().error(&message, Some(status));
                    return None;
                }
                if let Some(tx_r) = stream_tx.lock().unwrap().0.take() {
                    let _ = tx_r.send(error_response(&ctx.protocol, status, &message));
                }
                None
            } else {
                Some(error_response(&ctx.protocol, status, &message))
            }
        }
    }
}

fn handle_count_tokens(request: &NormalizedRequest) -> Response {
    let total = estimate_tokens(&request.system)
        + request
            .messages
            .iter()
            .map(|m| estimate_tokens(&m.text))
            .sum::<u64>()
        + request
            .tools
            .iter()
            .map(|t| estimate_tokens(&format!("{}{}", t.name, t.description)))
            .sum::<u64>();
    json_response(200, json!({ "input_tokens": total.max(1) }))
}

// ============ Axum 路由分发 ============

enum BodyLimitError {
    TooLarge(Option<usize>),
    ReadFailed(String),
}

async fn read_body_limited(
    headers: &HeaderMap,
    body: Body,
    limit: usize,
) -> Result<Bytes, BodyLimitError> {
    if let Some(raw_len) = headers.get(axum::http::header::CONTENT_LENGTH) {
        if let Ok(len_str) = raw_len.to_str() {
            if let Ok(parsed) = len_str.trim().parse::<usize>() {
                if parsed > limit {
                    return Err(BodyLimitError::TooLarge(Some(parsed)));
                }
            }
        }
    }
    match Limited::new(body, limit).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) => {
            if err.is::<LengthLimitError>() {
                return Err(BodyLimitError::TooLarge(None));
            }
            let mut src = err.as_ref().source();
            while let Some(s) = src {
                if s.downcast_ref::<LengthLimitError>().is_some() {
                    return Err(BodyLimitError::TooLarge(None));
                }
                src = s.source();
            }
            Err(BodyLimitError::ReadFailed(err.to_string()))
        }
    }
}

fn body_limit_error_response(
    protocol: &str,
    err: BodyLimitError,
    payload_limit: usize,
) -> Response {
    match err {
        BodyLimitError::TooLarge(Some(len)) => error_response(
            protocol,
            StatusCode::PAYLOAD_TOO_LARGE.as_u16(),
            &format!(
                "请求体过大（{} KB），超过当前上限 {} KB",
                len.div_ceil(1024),
                payload_limit / 1024
            ),
        ),
        BodyLimitError::TooLarge(None) => error_response(
            protocol,
            StatusCode::PAYLOAD_TOO_LARGE.as_u16(),
            &format!("请求体过大，超过当前上限 {} KB", payload_limit / 1024),
        ),
        BodyLimitError::ReadFailed(msg) => error_response(
            protocol,
            StatusCode::BAD_REQUEST.as_u16(),
            &format!("读取请求体失败：{msg}"),
        ),
    }
}

async fn handle_http_request(req: axum::extract::Request) -> Response {
    let (parts, body) = req.into_parts();
    let method = parts.method;
    let uri = parts.uri;
    let headers = parts.headers;
    static ANTHROPIC_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(/anthropic)?(/v1)?/messages$").unwrap());
    static ANTHROPIC_COUNT_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(/anthropic)?(/v1)?/messages/count_tokens$").unwrap());
    static OPENAI_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(/v1)?/chat/completions$").unwrap());
    static RESPONSES_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(/v1)?/responses$").unwrap());
    static GEMINI_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^/v1beta/models/(.+):(generateContent|streamGenerateContent)$").unwrap()
    });
    static MODELS_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(/v1)?/models$").unwrap());

    let raw_path = uri.path();
    let trimmed = raw_path.trim_end_matches('/');
    let path = if trimmed.is_empty() { "/" } else { trimmed };

    if method == Method::OPTIONS {
        return Response::builder()
            .status(StatusCode::NO_CONTENT)
            .header("access-control-allow-origin", "*")
            .header("access-control-allow-methods", "GET,POST,OPTIONS")
            .header("access-control-allow-headers", "*")
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::NO_CONTENT.into_response());
    }

    let is_anthropic = ANTHROPIC_RE.is_match(path);
    let is_anthropic_count = ANTHROPIC_COUNT_RE.is_match(path);
    let is_open_ai = OPENAI_RE.is_match(path);
    let is_responses = RESPONSES_RE.is_match(path);
    let gemini_caps = GEMINI_RE.captures(path);
    let protocol = if gemini_caps.is_some() {
        "gemini"
    } else if is_responses {
        "responses"
    } else if is_open_ai {
        "openai"
    } else {
        "anthropic"
    };

    let (cfg, shutdown_parent) = {
        let g = state().lock().unwrap();
        (g.config.clone(), g.shutdown.clone())
    };
    let req_cancel = shutdown_parent
        .map(|s| s.child_token())
        .unwrap_or_else(CancellationToken::new);

    if path == "/health" || path == "/" {
        return json_response(200, health_payload());
    }

    if path == "/internal/web-search" {
        let key_id = match authorize(&headers, &uri, cfg.require_api_key) {
            KeyCheck::Ok { key_id, .. } => key_id,
            KeyCheck::Err { status, message } => {
                return json_response(status, json!({ "error": message }));
            }
        };
        let query = query_param(&uri, "q")
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if query.is_empty() {
            return json_response(400, json!({ "error": "缺少查询参数 q" }));
        }
        let started = now_ms();
        let res = search_with_pool(&query, &cfg).await;
        if let Some(ref kid) = key_id {
            record_key_usage(
                kid,
                crate::types::ProxyKeyUsageRecord {
                    at: now_ms(),
                    model: "web_search".to_string(),
                    protocol: "web_search".to_string(),
                    ok: res.is_ok(),
                    credits: 0.0,
                    input_tokens: estimate_tokens(&query),
                    output_tokens: 0,
                    duration_ms: now_ms() - started,
                },
            );
        }
        return match res {
            Ok(results) => {
                json_response(200, json!({ "query": query, "count": results.len(), "results": results }))
            }
            Err(err) => json_response(502, json!({ "query": query, "error": err })),
        };
    }

    if path == "/kimi/search" {
        let key_id = match authorize(&headers, &uri, cfg.require_api_key) {
            KeyCheck::Ok { key_id, .. } => key_id,
            KeyCheck::Err { status, message } => {
                return json_response(status, json!({ "error": message }));
            }
        };
        if method != Method::POST {
            return json_response(405, json!({ "error": "只接受 POST" }));
        }
        let payload_limit = payload_limit_bytes(&cfg);
        let body_bytes = match read_body_limited(&headers, body, payload_limit).await {
            Ok(b) => b,
            Err(err) => return body_limit_error_response(protocol, err, payload_limit),
        };
        let query = if body_bytes.is_empty() {
            String::new()
        } else {
            let Ok(val) = serde_json::from_slice::<Value>(&body_bytes) else {
                return json_response(400, json!({ "error": "请求体不是 JSON" }));
            };
            val.get("text_query")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };
        if query.is_empty() {
            return json_response(400, json!({ "error": "缺少 text_query" }));
        }
        let started = now_ms();
        let res = search_with_pool(&query, &cfg).await;
        if let Some(ref kid) = key_id {
            record_key_usage(
                kid,
                crate::types::ProxyKeyUsageRecord {
                    at: now_ms(),
                    model: "web_search".to_string(),
                    protocol: "kimi_search".to_string(),
                    ok: res.is_ok(),
                    credits: 0.0,
                    input_tokens: estimate_tokens(&query),
                    output_tokens: 0,
                    duration_ms: now_ms() - started,
                },
            );
        }
        return match res {
            Ok(results) => {
                if cfg.log_requests {
                    log(
                        "info",
                        &format!(
                            "[WebSearch] Kimi Code 搜索「{query}」→ {} 条，{}ms",
                            results.len(),
                            now_ms() - started
                        ),
                    );
                }
                let list: Vec<Value> = results
                    .into_iter()
                    .map(|r| {
                        let mut obj = Map::new();
                        obj.insert("title".to_string(), json!(r.title));
                        obj.insert("url".to_string(), json!(r.url));
                        obj.insert(
                            "snippet".to_string(),
                            json!(r.snippet.unwrap_or_default()),
                        );
                        if let Some(ms) = r.published_date {
                            if let Some(dt) = DateTime::<Utc>::from_timestamp_millis(ms) {
                                obj.insert(
                                    "date".to_string(),
                                    json!(dt.format("%Y-%m-%d").to_string()),
                                );
                            }
                        }
                        if let Some(domain) = r.domain.filter(|d| !d.is_empty()) {
                            obj.insert("site_name".to_string(), json!(domain));
                        }
                        Value::Object(obj)
                    })
                    .collect();
                json_response(200, json!({ "search_results": list }))
            }
            Err(err) => {
                json_response(502, json!({ "error": format!("Kiro 联网搜索失败：{err}") }))
            }
        };
    }

    if path == "/internal/kiro-models" {
        if let Err((status, message)) = authorized(&headers, &uri, cfg.require_api_key) {
            return json_response(status, json!({ "error": message }));
        }
        return match raw_kiro_models(&cfg).await {
            Ok(val) => json_response(200, val),
            Err(err) => json_response(502, json!({ "error": err })),
        };
    }

    if MODELS_RE.is_match(path) {
        let has_client_version = query_param(&uri, "client_version").is_some();
        let catalog = if has_client_version {
            codex_catalog(&cfg)
        } else {
            None
        };
        return json_response(200, catalog.unwrap_or_else(model_list));
    }

    if path == "/v1beta/models" {
        return json_response(200, gemini_model_list());
    }

    if path.starts_with("/admin/") {
        if let Err((status, message)) = admin_authorized(&headers, &uri) {
            return json_response(status, json!({ "error": message }));
        }
        if method != Method::GET {
            return json_response(405, json!({ "error": "只接受 GET" }));
        }
        let limit = query_param(&uri, "limit").and_then(|s| s.parse::<usize>().ok());
        return match admin_route(path, limit) {
            Some(val) => json_response(200, val),
            None => json_response(404, json!({ "error": format!("不支持的管理接口：{path}") })),
        };
    }

    if !is_anthropic && !is_anthropic_count && !is_open_ai && !is_responses && gemini_caps.is_none()
    {
        return error_response(protocol, 404, &format!("不支持的路径：{path}"));
    }

    if method != Method::POST {
        return error_response(protocol, 405, "只接受 POST");
    }

    let (key_id, key_name, key_value) = match authorize(&headers, &uri, cfg.require_api_key) {
        KeyCheck::Ok {
            key_id,
            key_name,
            key_value,
        } => (key_id, key_name, key_value),
        KeyCheck::Err { status, message } => {
            return error_response(protocol, status, &message);
        }
    };

    let payload_limit = payload_limit_bytes(&cfg);
    let body_bytes = match read_body_limited(&headers, body, payload_limit).await {
        Ok(b) => b,
        Err(err) => return body_limit_error_response(protocol, err, payload_limit),
    };

    let body_obj: Map<String, Value> = if body_bytes.is_empty() {
        Map::new()
    } else {
        match serde_json::from_slice::<Value>(&body_bytes) {
            Ok(Value::Object(m)) => m,
            _ => return error_response(protocol, 400, "请求体不是合法 JSON"),
        }
    };

    let request = if let Some(caps) = gemini_caps.as_ref() {
        normalize_gemini_request(&body_obj, &caps[1], &caps[2] == "streamGenerateContent")
    } else if is_responses {
        normalize_responses_request(&body_obj)
    } else if is_open_ai {
        normalize_open_ai_request(&body_obj)
    } else {
        normalize_anthropic_request(&body_obj)
    };

    if is_anthropic_count {
        return handle_count_tokens(&request);
    }

    if request.messages.is_empty() {
        return error_response(
            protocol,
            400,
            if gemini_caps.is_some() {
                "contents 不能为空"
            } else {
                "messages 不能为空"
            },
        );
    }

    let client = detect_client(&headers, key_value.as_deref(), path);

    handle_chat(HandleContext {
        protocol: protocol.to_string(),
        path: path.to_string(),
        request,
        headers,
        cancel: req_cancel,
        key_id,
        key_name,
        key_value,
        client,
    })
    .await
}

// ============ API 端点在线调试 ============

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyTryInput {
    pub method: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyTryResult {
    pub status: u16,
    pub status_text: String,
    pub duration_ms: i64,
    pub content_type: String,
    pub body: String,
    pub raw: String,
    pub formatted: bool,
    pub truncated: bool,
}

fn format_for_display(text: &str, content_type: &str) -> (String, bool, bool) {
    static JSON_CT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)json").unwrap());
    static JSON_START_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*[\[\{]").unwrap());

    let mut body = text.to_string();
    let mut formatted = false;
    if JSON_CT_RE.is_match(content_type) || JSON_START_RE.is_match(text) {
        if let Ok(parsed) = serde_json::from_str::<Value>(text) {
            if let Ok(pretty) = serde_json::to_string_pretty(&parsed) {
                body = pretty;
                formatted = true;
            }
        }
    }

    let char_count = body.chars().count();
    if char_count <= TRY_BODY_LIMIT {
        return (body, formatted, false);
    }

    // 按字符上限截断，再找最后一个换行符
    let prefix: String = body.chars().take(TRY_BODY_LIMIT).collect();
    let final_body = match prefix.rfind('\n') {
        Some(pos) if pos > 0 => prefix[..pos].to_string(),
        _ => prefix,
    };
    (final_body, formatted, true)
}

pub async fn try_proxy_endpoint(input: ProxyTryInput) -> Result<ProxyTryResult, String> {
    static VALID_PATH_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^/[\w\-./:*?=&%]*$").unwrap());

    let (running, cfg) = {
        let g = state().lock().unwrap();
        (g.running, g.config.clone())
    };
    if !running {
        return Err("本地反代还没启动，先打开上面的开关".to_string());
    }
    if !VALID_PATH_RE.is_match(&input.path) {
        return Err("路径不合法".to_string());
    }

    let url = format!("http://127.0.0.1:{}{}", cfg.port, input.path);
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_millis(TRY_TIMEOUT_MS))
        .build()
        .map_err(|e| e.to_string())?;

    let method = reqwest::Method::from_bytes(input.method.as_bytes()).map_err(|e| e.to_string())?;
    let mut req = client.request(method, &url);
    let key = cfg.api_key.trim();
    if !key.is_empty() {
        req = req
            .header("authorization", format!("Bearer {key}"))
            .header("x-api-key", key)
            .header("x-goog-api-key", key);
    }
    if input.method.eq_ignore_ascii_case("POST") {
        req = req
            .header("content-type", "application/json")
            .header("anthropic-version", "2023-06-01")
            .body(input.body.unwrap_or_else(|| "{}".to_string()));
    }

    let started = now_ms();
    let res = req.send().await.map_err(|e| {
        if e.is_timeout() {
            format!("请求超时（{} 秒）", TRY_TIMEOUT_MS / 1000)
        } else {
            e.to_string()
        }
    })?;
    let status = res.status().as_u16();
    let status_text = res.status().canonical_reason().unwrap_or("").to_string();
    let content_type = res
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let raw = res.text().await.map_err(|e| e.to_string())?;
    let duration_ms = now_ms() - started;
    let (body, formatted, truncated) = format_for_display(&raw, &content_type);

    Ok(ProxyTryResult {
        status,
        status_text,
        duration_ms,
        content_type,
        body,
        raw,
        formatted,
        truncated,
    })
}

// ============ 生命周期 ============

async fn handle_kiro_ide_route(req: axum::extract::Request) -> Response {
    crate::kiro::ide::handle_ide_http("local", req).await
}

pub fn build_proxy_router() -> Router {
    Router::new()
        .route("/kiro-ide/{*rest}", axum::routing::any(handle_kiro_ide_route))
        .route("/kiro-ide", axum::routing::any(handle_kiro_ide_route))
        .fallback(handle_http_request)
        .layer(DefaultBodyLimit::disable())
}

#[doc(hidden)]
pub fn set_proxy_config_for_test(cfg: ProxyConfig) {
    let mut g = state().lock().unwrap();
    g.config = cfg;
}

pub async fn start_proxy() -> Result<ProxyStatus, String> {
    ensure_persisted_loaded();
    let lock = START_STOP_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;

    let cfg = get_proxy_config();
    {
        let mut g = state().lock().unwrap();
        g.config = cfg.clone();
        if g.running {
            return Ok(build_status_locked(&g));
        }
        g.last_error.clear();
    }

    let bind_addr = format!("{}:{}", host_of(&cfg), cfg.port);
    let listener = match tokio::net::TcpListener::bind(&bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            let msg = if e.kind() == std::io::ErrorKind::AddrInUse {
                format!("端口 {} 已被占用，换一个端口再试", cfg.port)
            } else {
                e.to_string()
            };
            {
                let mut g = state().lock().unwrap();
                g.last_error = msg.clone();
            }
            push_status();
            return Err(msg);
        }
    };

    let shutdown = CancellationToken::new();
    let shutdown_clone = shutdown.clone();

    let app = build_proxy_router();

    let handle = tokio::runtime::Handle::current();
    handle.spawn(async move {
        let srv = axum::serve(listener, app).with_graceful_shutdown(async move {
            shutdown_clone.cancelled().await;
        });
        if let Err(e) = srv.await {
            let msg = e.to_string();
            {
                let mut g = state().lock().unwrap();
                g.last_error = msg.clone();
                g.running = false;
                g.started_at = 0;
                g.shutdown = None;
            }
            log("warn", &format!("[Proxy] 运行时错误：{msg}"));
            push_status();
        }
    });

    {
        let mut g = state().lock().unwrap();
        g.running = true;
        g.started_at = now_ms();
        g.shutdown = Some(shutdown);
    }
    crate::kiro::ide::ide_listening("local", cfg.port);
    log("info", &format!("[Proxy] 已启动：http://{bind_addr}"));

    if get_proxy_models().is_none() {
        tokio::runtime::Handle::current().spawn(async {
            if let Err(e) = refresh_proxy_models().await {
                log("warn", &format!("[Proxy] 启动时拉取模型列表失败：{e}"));
            }
        });
    }

    push_status();
    Ok(proxy_status())
}

pub fn stop_proxy() -> ProxyStatus {
    crate::kiro::ide::pause_ide("local");
    flush_usage();
    flush_proxy_logs();
    let (shutdown, was_running) = {
        let mut g = state().lock().unwrap();
        let was = g.running;
        g.running = false;
        g.started_at = 0;
        (g.shutdown.take(), was)
    };
    if let Some(tok) = shutdown {
        tok.cancel();
    }
    if was_running {
        log("info", "[Proxy] 已停止");
    }
    push_status();
    proxy_status()
}

pub async fn apply_proxy_config(next: ProxyConfig) -> Result<ProxyStatus, String> {
    let need_restart = {
        let mut g = state().lock().unwrap();
        let restart = g.running
            && (next.port != g.config.port || next.allow_lan != g.config.allow_lan);
        g.config = next.clone();
        restart
    };
    apply_network_config(&next);
    if need_restart {
        stop_proxy();
        start_proxy().await?;
    }
    push_status();
    Ok(proxy_status())
}

pub fn flush_proxy_data() {
    flush_usage();
    flush_proxy_logs();
}

pub fn shutdown_proxy_sync() {
    flush_usage();
    flush_proxy_logs();
    let shutdown = {
        let mut g = state().lock().unwrap();
        g.running = false;
        g.started_at = 0;
        g.shutdown.take()
    };
    if let Some(tok) = shutdown {
        tok.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_stream_retry_buffer_discards_failed_attempt() {
        let mut staging = AttemptBuffer::default();
        let mut collected = CollectedResult {
            search_blocks: Vec::new(),
            text: String::new(),
            thinking: String::new(),
            tool_calls: Vec::new(),
            stop_reason: "end_turn".to_string(),
            usage: StreamUsage {
                input_tokens: 10,
                output_tokens: 0,
            },
        };
        let mut search_calls = Vec::new();
        let mut events = ProxyStreamEvents::default();

        // Attempt 1 emits partial text and a tool call, then fails.
        staging.text.push_str("partial-");
        staging.thinking.push_str("draft-think");
        staging.tool_calls.push(StreamToolCall {
            tool_use_id: "tool_bad".to_string(),
            name: "read_file".to_string(),
            input: serde_json::Map::new(),
        });
        staging.search_calls.push(StreamToolCall {
            tool_use_id: "search_bad".to_string(),
            name: WEB_SEARCH_TOOL.to_string(),
            input: serde_json::Map::new(),
        });
        staging.events.text += 1;
        staging.events.thinking += 1;
        staging.events.tool_calls += 1;
        staging.events.search_calls += 1;

        // on_reset_attempt clears staging before retry.
        staging.clear();

        // Attempt 2 succeeds with clean output and tool call.
        staging.text.push_str("final ok");
        staging.tool_calls.push(StreamToolCall {
            tool_use_id: "tool_ok".to_string(),
            name: "read_file".to_string(),
            input: serde_json::Map::new(),
        });
        staging.events.text += 1;
        staging.events.tool_calls += 1;

        commit_non_stream_attempt(&mut staging, &mut collected, &mut search_calls, &mut events);

        assert_eq!(collected.text, "final ok");
        assert_eq!(collected.thinking, "");
        assert_eq!(collected.tool_calls.len(), 1);
        assert_eq!(collected.tool_calls[0].tool_use_id, "tool_ok");
        assert!(search_calls.is_empty());
        assert_eq!(events.text, 1);
        assert_eq!(events.thinking, 0);
        assert_eq!(events.tool_calls, 1);
        assert_eq!(events.search_calls, 0);
    }

    // N10 + N4: AttemptBuffer records non-stream first_token_at and resets it on retry.
    #[test]
    fn non_stream_attempt_buffer_records_and_resets_first_token_at() {
        let mut staging = AttemptBuffer::default();
        assert!(staging.first_token_at.is_none());
        staging.first_token_at = Some(12345);
        staging.search_calls.push(StreamToolCall {
            tool_use_id: "s1".to_string(),
            name: WEB_SEARCH_TOOL.to_string(),
            input: serde_json::Map::new(),
        });
        staging.events.search_calls = 1;
        staging.clear();
        assert!(staging.first_token_at.is_none());
        assert!(staging.search_calls.is_empty());
        assert_eq!(staging.events.search_calls, 0);
    }

    // R5 + N9: aggregate_account_usages merges multi-round usage per account and preserves earlier rounds on failure.
    #[test]
    fn aggregate_account_usages_merges_rounds_and_preserves_failures() {
        let r1_a = RoundUsage {
            account: PoolIdentity {
                id: "acc-a".to_string(),
                email: "a@example.com".to_string(),
            },
            credits: 1.5,
            input_tokens: 100,
            output_tokens: 20,
            cache_read: 0,
            cache_write: 0,
            cache_estimated: false,
            duration_ms: 120,
        };
        let r2_a = RoundUsage {
            account: PoolIdentity {
                id: "acc-a".to_string(),
                email: "a@example.com".to_string(),
            },
            credits: 2.5,
            input_tokens: 200,
            output_tokens: 30,
            cache_read: 0,
            cache_write: 0,
            cache_estimated: false,
            duration_ms: 180,
        };

        // 2-round same-account success -> 1 entry, full total duration, summed credits/tokens.
        let ok_same = aggregate_account_usages(&[r1_a.clone(), r2_a.clone()], None, 350);
        assert_eq!(ok_same.len(), 1);
        assert_eq!(ok_same[0].account_id, "acc-a");
        assert!(!ok_same[0].failed);
        assert!((ok_same[0].credits - 4.0).abs() < 1e-9);
        assert_eq!(ok_same[0].input_tokens, 300);
        assert_eq!(ok_same[0].output_tokens, 50);
        assert_eq!(ok_same[0].duration_ms, 350);

        // Round 1 ok (A) + Round 2 fail (A) -> 1 failed entry preserving Round 1 credits/tokens & full duration.
        let fail_same = aggregate_account_usages(
            &[r1_a.clone()],
            Some(("acc-a", "a@example.com")),
            300,
        );
        assert_eq!(fail_same.len(), 1);
        assert_eq!(fail_same[0].account_id, "acc-a");
        assert!(fail_same[0].failed);
        assert!((fail_same[0].credits - 1.5).abs() < 1e-9);
        assert_eq!(fail_same[0].input_tokens, 100);
        assert_eq!(fail_same[0].duration_ms, 300);

        // Round 1 ok (A) + Round 2 fail (B) -> both preserved cleanly.
        let fail_diff = aggregate_account_usages(
            &[r1_a],
            Some(("acc-b", "b@example.com")),
            320,
        );
        assert_eq!(fail_diff.len(), 2);
        assert_eq!(fail_diff[0].account_id, "acc-a");
        assert!(!fail_diff[0].failed);
        assert!((fail_diff[0].credits - 1.5).abs() < 1e-9);
        assert_eq!(fail_diff[0].duration_ms, 120);
        assert_eq!(fail_diff[1].account_id, "acc-b");
        assert!(fail_diff[1].failed);
        assert_eq!(fail_diff[1].duration_ms, 200);
    }

    static SERVER_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn make_server_test_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kiro-server-test-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    // N8: Streaming Limited body check rejects both Content-Length and chunked > limit with 413.
    #[tokio::test]
    async fn streaming_body_limit_rejects_content_length_and_chunked_413() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let _g = SERVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = make_server_test_dir("n8");
        crate::store::init_store_at(dir.clone());
        crate::store::set_proxy_api_keys(Vec::new());
        let cfg = crate::store::save_proxy_config(json!({
            "apiKey": "sk-test-n8",
            "requireApiKey": true,
            "payloadLimitKB": 256
        }));
        set_proxy_config_for_test(cfg);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_proxy_router();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // 1) Content-Length header larger than 256 KiB rejected without sending body.
        {
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            let req = "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nx-api-key: sk-test-n8\r\nContent-Type: application/json\r\nContent-Length: 300000\r\nConnection: close\r\n\r\n";
            s.write_all(req.as_bytes()).await.unwrap();
            s.flush().await.unwrap();
            let mut resp = vec![0u8; 4096];
            let n = tokio::time::timeout(std::time::Duration::from_secs(2), s.read(&mut resp))
                .await
                .unwrap()
                .unwrap();
            let head = String::from_utf8_lossy(&resp[..n]);
            assert!(head.starts_with("HTTP/1.1 413"), "expected 413 for Content-Length, got: {head}");
        }

        // 2) Chunked body exceeding 256 KiB rejected mid-stream with 413.
        {
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            let head = "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nx-api-key: sk-test-n8\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            s.write_all(head.as_bytes()).await.unwrap();
            let chunk = "a".repeat(40 * 1024);
            let framed = format!("{:x}\r\n{chunk}\r\n", chunk.len());
            for _ in 0..8 {
                if s.write_all(framed.as_bytes()).await.is_err() {
                    break;
                }
            }
            let _ = s.write_all(b"0\r\n\r\n").await;
            let _ = s.flush().await;
            let mut resp = vec![0u8; 4096];
            let n = tokio::time::timeout(std::time::Duration::from_secs(2), s.read(&mut resp))
                .await
                .unwrap()
                .unwrap();
            let text = String::from_utf8_lossy(&resp[..n]);
            assert!(text.starts_with("HTTP/1.1 413"), "expected 413 for chunked stream, got: {text}");
        }

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    // N6: Direct search endpoints (/internal/web-search and /kimi/search) record local key usage.
    #[tokio::test]
    async fn direct_search_endpoints_record_key_usage() {
        let _g = SERVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = make_server_test_dir("n6");
        crate::store::init_store_at(dir.clone());
        crate::store::set_account_data(crate::types::AccountStoreData::default());
        crate::store::set_key_data(crate::types::KeyGatewayData::default());
        crate::store::set_proxy_api_keys(vec![crate::types::ProxyApiKey {
            id: "k-search-n6".to_string(),
            name: "search".to_string(),
            key: "sk-search-n6".to_string(),
            credit_limit: 0.0,
            enabled: true,
            created_at: now_ms(),
            is_default: None,
            extra: Default::default(),
        }]);
        crate::proxy::keys::reset_proxy_key_usage("k-search-n6");

        let mut cfg = ProxyConfig::default();
        cfg.require_api_key = true;
        set_proxy_config_for_test(cfg);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_proxy_router();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder().http1_only().build().unwrap();
        let r1 = client
            .get(format!("http://{addr}/internal/web-search?q=rust+lang"))
            .header("Authorization", "Bearer sk-search-n6")
            .send()
            .await
            .unwrap();
        assert_eq!(r1.status().as_u16(), 502); // empty pool

        let r2 = client
            .post(format!("http://{addr}/kimi/search"))
            .header("Authorization", "Bearer sk-search-n6")
            .json(&json!({ "text_query": "axum router" }))
            .send()
            .await
            .unwrap();
        assert_eq!(r2.status().as_u16(), 502); // empty pool

        let u = crate::proxy::keys::proxy_key_usage("k-search-n6");
        assert_eq!(u.total.requests, 2);
        assert_eq!(u.total.failed, 2);

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
