use crate::events::{emit, AppEvent};
use crate::kiro::ide::{handle_ide_http, ide_listening, pause_ide};
use crate::logging::log;
use crate::net::client;
use crate::net::outbound_log::record_outbound;
use crate::relay::log_store::{
    append_relay_log, clear_relay_logs, flush_relay_logs, init_relay_logs, log_generation,
    next_relay_log_id, update_relay_log,
};
use crate::relay::providers::relay_endpoints;
use crate::runtime;
use crate::store::{
    get_proxy_client_connection, get_relay_provider, get_relay_server_config, has_relay_providers,
    relay_target_of_key, save_relay_server_config,
};
use crate::types::{ProxyClientConnection, RelayLogEntry, RelayServerStatus};
use crate::utils::now_ms;
use axum::body::{to_bytes, Body};
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::Response;
use axum::routing::{any, get, post};
use axum::Router;
use base64::Engine;
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
const MAX_PARSE_BYTES: usize = 8 * 1024 * 1024;
const HEADERS_TIMEOUT_MS: u64 = 10 * 60 * 1000;
const ERROR_SNIPPET: usize = 300;

const DROP_REQUEST_HEADERS: &[&str] = &[
    "host",
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authorization",
    "transfer-encoding",
    "upgrade",
    "te",
    "trailer",
    "content-length",
    "accept-encoding",
    "authorization",
    "x-kml-provider-id",
    "x-api-key",
    "api-key",
    "x-goog-api-key",
];

const DROP_RESPONSE_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "transfer-encoding",
    "content-encoding",
    "content-length",
    "set-cookie",
    "alt-svc",
];

struct ServerRuntime {
    running: bool,
    port: u16,
    last_error: String,
    closing: bool,
    cancel: Option<CancellationToken>,
}

static SERVER_STATE: OnceLock<Mutex<ServerRuntime>> = OnceLock::new();
static START_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn server_state() -> &'static Mutex<ServerRuntime> {
    SERVER_STATE.get_or_init(|| {
        Mutex::new(ServerRuntime {
            running: false,
            port: get_relay_server_config().port,
            last_error: String::new(),
            closing: false,
            cancel: None,
        })
    })
}

fn start_lock() -> &'static tokio::sync::Mutex<()> {
    START_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

pub fn relay_server_status() -> RelayServerStatus {
    let cfg = get_relay_server_config();
    let g = server_state().lock().unwrap();
    let port = if g.running { g.port } else { cfg.port };
    RelayServerStatus {
        disabled: cfg.disabled,
        running: g.running,
        port,
        base_url: format!("http://127.0.0.1:{port}"),
        error: (!g.last_error.is_empty()).then(|| g.last_error.clone()),
    }
}

fn push_status() {
    emit(AppEvent::RelayStatusChanged(relay_server_status()));
}

pub fn clear_relay_request_logs() {
    clear_relay_logs();
}

// ============ Auth & Routing Helpers ============

#[derive(Debug, Clone, Copy)]
enum AuthStyle {
    Bearer,
    XApiKey,
    ApiKey,
    XGoogApiKey,
    Query,
}

struct ClientAuth {
    key: String,
    style: AuthStyle,
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

fn extract_query_param(query: &str, name: &str) -> Option<String> {
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if k == name && !v.is_empty() {
            return Some(v.into_owned());
        }
    }
    None
}

fn strip_query_param(query: &str, name: &str) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if k != name {
            ser.append_pair(&k, &v);
        }
    }
    ser.finish()
}

fn client_auth(headers: &HeaderMap, query: &str) -> Option<ClientAuth> {
    let auth = header_str(headers, "authorization");
    if auth.len() > 7 && auth[..7].eq_ignore_ascii_case("bearer ") {
        let key = auth[7..].trim();
        if !key.is_empty() {
            return Some(ClientAuth {
                key: key.to_string(),
                style: AuthStyle::Bearer,
            });
        }
    }
    for (hdr, style) in [
        ("x-api-key", AuthStyle::XApiKey),
        ("api-key", AuthStyle::ApiKey),
        ("x-goog-api-key", AuthStyle::XGoogApiKey),
    ] {
        let val = header_str(headers, hdr).trim();
        if !val.is_empty() {
            return Some(ClientAuth {
                key: val.to_string(),
                style,
            });
        }
    }
    extract_query_param(query, "key").map(|key| ClientAuth {
        key,
        style: AuthStyle::Query,
    })
}

fn upstream_target(base_url: &str, pathname: &str, anthropic_hint: bool) -> (String, &'static str) {
    let (anthropic_base, openai_base) = relay_endpoints(base_url);
    let path = pathname.trim_end_matches('/');
    let path = if path.is_empty() { "/" } else { path };

    if path == "/v1/messages" || path == "/v1/messages/count_tokens" {
        return (format!("{anthropic_base}{path}"), "anthropic");
    }
    if anthropic_hint && (path == "/v1/models" || path.starts_with("/v1/models/")) {
        return (format!("{anthropic_base}{path}"), "models");
    }
    let rest = if let Some(s) = path.strip_prefix("/v1/") {
        format!("/{s}")
    } else if path == "/v1" {
        String::new()
    } else {
        path.to_string()
    };
    let protocol = if rest == "/chat/completions" {
        "openai"
    } else if rest == "/responses" || rest.starts_with("/responses/") {
        "responses"
    } else if rest == "/models" || rest.starts_with("/models/") {
        "models"
    } else {
        "other"
    };
    (format!("{openai_base}{rest}"), protocol)
}

fn error_response(status: u16, message: &str, protocol: &str) -> Response {
    let body = if protocol == "anthropic" {
        json!({
            "type": "error",
            "error": {
                "type": if status == 401 { "authentication_error" } else { "api_error" },
                "message": message,
            }
        })
    } else {
        json!({
            "error": {
                "message": message,
                "type": if status == 401 { "invalid_request_error" } else { "upstream_error" },
                "code": status,
            }
        })
    };
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Body::from(serde_json::to_vec(&body).unwrap_or_default()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn mask_secrets(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for s in secrets {
        if !s.is_empty() {
            out = out.replace(s, "***");
        }
    }
    out
}

fn error_snippet(raw: &str, secrets: &[&str]) -> String {
    let masked = mask_secrets(raw, secrets);
    let flat = masked.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > ERROR_SNIPPET {
        let mut s: String = flat.chars().take(ERROR_SNIPPET).collect();
        s.push('…');
        s
    } else {
        flat
    }
}

// ============ Usage Extraction ============

#[derive(Default)]
struct UsageTally {
    input: Option<u64>,
    output: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    model: Option<String>,
    error: Option<String>,
}

fn json_num(v: Option<&Value>) -> Option<u64> {
    let val = v?;
    if let Some(n) = val.as_u64() {
        return Some(n);
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() && f >= 0.0 {
            return Some(f.trunc() as u64);
        }
    }
    None
}

fn error_of(data: &serde_json::Map<String, Value>) -> Option<String> {
    let err = data.get("error")?;
    if let Some(s) = err.as_str() {
        return Some(s.to_string());
    }
    err.get("message")
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

fn absorb_anthropic_usage(tally: &mut UsageTally, usage: Option<&serde_json::Map<String, Value>>) {
    let Some(u) = usage else {
        return;
    };
    if let Some(v) = json_num(u.get("input_tokens")) {
        tally.input = Some(v);
    }
    if let Some(v) = json_num(u.get("output_tokens")) {
        tally.output = Some(v);
    }
    if let Some(v) = json_num(u.get("cache_read_input_tokens")) {
        tally.cache_read = Some(v);
    }
    if let Some(v) = json_num(u.get("cache_creation_input_tokens")) {
        tally.cache_write = Some(v);
    }
}

fn absorb_openai_usage(
    tally: &mut UsageTally,
    usage: Option<&serde_json::Map<String, Value>>,
    responses: bool,
) {
    let Some(u) = usage else {
        return;
    };
    let chat_input = json_num(u.get("prompt_tokens"));
    let chat_output = json_num(u.get("completion_tokens"));
    let chat_details = u.get("prompt_tokens_details").and_then(|v| v.as_object());

    let resp_input = json_num(u.get("input_tokens"));
    let resp_output = json_num(u.get("output_tokens"));
    let resp_details = u.get("input_tokens_details").and_then(|v| v.as_object());

    let (p_in, p_out, p_det, s_in, s_out, s_det) = if responses {
        (resp_input, resp_output, resp_details, chat_input, chat_output, chat_details)
    } else {
        (chat_input, chat_output, chat_details, resp_input, resp_output, resp_details)
    };

    let prompt = p_in.or(s_in);
    let cache_read = p_det
        .and_then(|d| json_num(d.get("cached_tokens")))
        .unwrap_or(0)
        .max(
            s_det
                .and_then(|d| json_num(d.get("cached_tokens")))
                .unwrap_or(0),
        )
        .max(json_num(u.get("cache_read_input_tokens")).unwrap_or(0));
    let cache_write = json_num(u.get("cache_creation_input_tokens"))
        .or_else(|| p_det.and_then(|d| json_num(d.get("cache_creation_tokens"))))
        .or_else(|| s_det.and_then(|d| json_num(d.get("cache_creation_tokens"))))
        .unwrap_or(0);
    if let Some(p) = prompt {
        tally.input = Some(p.saturating_sub(cache_read).saturating_sub(cache_write));
    }
    if let Some(out) = p_out.or(s_out) {
        tally.output = Some(out);
    }
    tally.cache_read = Some(cache_read);
    tally.cache_write = Some(cache_write);
}

fn absorb_event(protocol: &str, tally: &mut UsageTally, data: &Value) {
    let Some(obj) = data.as_object() else {
        return;
    };
    if let Some(err) = error_of(obj) {
        tally.error = Some(err);
    }
    if protocol == "anthropic" {
        if obj.get("type").and_then(|v| v.as_str()) == Some("message_start") {
            if let Some(msg) = obj.get("message").and_then(|v| v.as_object()) {
                if let Some(m) = msg.get("model").and_then(|v| v.as_str()) {
                    tally.model = Some(m.to_string());
                }
                absorb_anthropic_usage(tally, msg.get("usage").and_then(|v| v.as_object()));
                return;
            }
        }
        if let Some(m) = obj.get("model").and_then(|v| v.as_str()) {
            tally.model = Some(m.to_string());
        }
        absorb_anthropic_usage(tally, obj.get("usage").and_then(|v| v.as_object()));
    } else if protocol == "responses" {
        let resp = obj
            .get("response")
            .and_then(|v| v.as_object())
            .unwrap_or(obj);
        if let Some(m) = resp.get("model").and_then(|v| v.as_str()) {
            tally.model = Some(m.to_string());
        }
        if let Some(err_msg) = resp
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|v| v.as_str())
        {
            tally.error = Some(err_msg.to_string());
        }
        absorb_openai_usage(tally, resp.get("usage").and_then(|v| v.as_object()), true);
    } else if protocol == "openai" {
        if let Some(m) = obj.get("model").and_then(|v| v.as_str()) {
            tally.model = Some(m.to_string());
        }
        absorb_openai_usage(tally, obj.get("usage").and_then(|v| v.as_object()), false);
    }
}

fn find_sse_boundary(s: &str) -> Option<(usize, usize)> {
    let b = s.as_bytes();
    let mut i = 0;
    while i + 1 < b.len() {
        if b[i] == b'\n' && b[i + 1] == b'\n' {
            return Some((i, 2));
        }
        if i + 3 < b.len() && b[i] == b'\r' && b[i + 1] == b'\n' && b[i + 2] == b'\r' && b[i + 3] == b'\n' {
            return Some((i, 4));
        }
        i += 1;
    }
    None
}

fn extract_sse_data(record: &str) -> String {
    let mut lines = Vec::new();
    for line in record.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(rest) = line.strip_prefix("data:") {
            lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    lines.join("\n")
}

fn is_injected_usage_chunk(data: Option<&Value>) -> bool {
    let Some(obj) = data.and_then(|v| v.as_object()) else {
        return false;
    };
    obj.get("usage").is_some_and(|u| u.is_object())
        && obj
            .get("choices")
            .and_then(|c| c.as_array())
            .is_some_and(|a| a.is_empty())
}

fn finish_entry(
    gen: u64,
    mut entry: RelayLogEntry,
    started_at: i64,
    ok: bool,
    tally: Option<&UsageTally>,
    error: Option<String>,
) {
    if gen != log_generation() {
        return;
    }
    entry.duration_ms = Some((now_ms() - started_at).max(0));
    entry.state = if ok { "success" } else { "error" }.to_string();
    if let Some(err) = error {
        entry.error = Some(err);
    }
    if let Some(t) = tally {
        if let Some(ref rm) = t.model {
            if !rm.is_empty() && rm != &entry.model {
                entry.response_model = Some(rm.clone());
            }
        }
        if t.input.is_some() || t.output.is_some() {
            entry.input_tokens = Some(t.input.unwrap_or(0));
            entry.output_tokens = Some(t.output.unwrap_or(0));
            entry.cache_read_tokens = Some(t.cache_read.unwrap_or(0));
            entry.cache_write_tokens = Some(t.cache_write.unwrap_or(0));
        }
    }
    let summary_status = entry
        .http_status
        .map(|s| s.to_string())
        .unwrap_or_else(|| "-".to_string());
    let summary_err = entry
        .error
        .as_deref()
        .map(|e| format!(" {}", e.chars().take(120).collect::<String>()))
        .unwrap_or_default();
    log(
        if ok { "info" } else { "warn" },
        &format!(
            "[Relay] {} → {} {} {} {}ms{}",
            entry.client.as_deref().unwrap_or("-"),
            entry.provider_name,
            entry.path,
            summary_status,
            entry.duration_ms.unwrap_or(0),
            summary_err
        ),
    );
    update_relay_log(entry);
}

// ============ Request Forwarding ============

async fn forward_request(req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let method = parts.method;
    let headers = parts.headers;
    let uri = parts.uri;
    let pathname = uri.path().to_string();
    let query = uri.query().unwrap_or("").to_string();

    if method == Method::OPTIONS {
        return Response::builder()
            .status(StatusCode::NO_CONTENT)
            .header("access-control-allow-origin", "*")
            .header("access-control-allow-methods", "GET, POST, OPTIONS")
            .header("access-control-allow-headers", "*")
            .body(Body::empty())
            .unwrap_or_else(|_| Response::new(Body::empty()));
    }

    if method == Method::GET && (pathname == "/" || pathname == "/health") {
        let text = serde_json::to_vec(&json!({
            "ok": true,
            "service": "kiro-manager-lite-relay",
        }))
        .unwrap_or_default();
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(text))
            .unwrap_or_else(|_| Response::new(Body::empty()));
    }

    let guess_protocol = if pathname.contains("/messages") {
        "anthropic"
    } else {
        "openai"
    };

    let Some(auth) = client_auth(&headers, &query) else {
        return error_response(401, "API Key 无效", guess_protocol);
    };
    let Some(target) = relay_target_of_key(&auth.key) else {
        return error_response(401, "API Key 无效", guess_protocol);
    };

    let connection = get_proxy_client_connection(&target);
    let provider = match &connection {
        Some(ProxyClientConnection::Relay { provider_id }) => get_relay_provider(provider_id),
        _ => None,
    };
    let Some(provider) = provider else {
        let (status, msg) = match connection {
            Some(ProxyClientConnection::Relay { .. }) => (503, "所选供应商已被删除或不可用"),
            _ => (401, "当前客户端尚未接入 API 反代供应商"),
        };
        return error_response(status, msg, guess_protocol);
    };

    if target == "cursor" {
        if let Some(expected_hdr) = headers.get("x-kml-provider-id").and_then(|v| v.to_str().ok()) {
            let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(provider.id.as_bytes());
            if expected_hdr != encoded {
                return error_response(
                    409,
                    "客户端当前供应商已切换，请刷新目录后重试",
                    guess_protocol,
                );
            }
        }
    }

    let anthropic_hint = headers.contains_key("anthropic-version");
    let (upstream_base, protocol) = upstream_target(&provider.base_url, &pathname, anthropic_hint);
    let cleaned_query = strip_query_param(&query, "key");
    let final_url = if cleaned_query.is_empty() {
        upstream_base
    } else {
        format!("{upstream_base}?{cleaned_query}")
    };

    let started_at = now_ms();
    let gen = log_generation();
    let mut entry = RelayLogEntry {
        id: next_relay_log_id(),
        at: started_at,
        client: Some(target.clone()),
        provider_id: provider.id.clone(),
        provider_name: provider.name.clone(),
        protocol: protocol.to_string(),
        path: pathname.clone(),
        stream: false,
        model: String::new(),
        response_model: None,
        state: "pending".to_string(),
        http_status: None,
        duration_ms: None,
        input_tokens: None,
        output_tokens: None,
        cache_read_tokens: None,
        cache_write_tokens: None,
        error: None,
    };
    append_relay_log(entry.clone());

    let mut req_body: Option<Vec<u8>> = None;
    let mut filter_usage_chunk = false;
    if method != Method::GET && method != Method::HEAD {
        match to_bytes(body, MAX_BODY_BYTES).await {
            Ok(bytes) => {
                if !bytes.is_empty() {
                    if let Ok(mut parsed) = serde_json::from_slice::<Value>(&bytes) {
                        if let Some(m) = parsed.get("model").and_then(|v| v.as_str()) {
                            entry.model = m.to_string();
                        }
                        entry.stream = parsed.get("stream").and_then(|v| v.as_bool()) == Some(true);
                        if protocol == "openai" && entry.stream {
                            let has_include = parsed
                                .get("stream_options")
                                .and_then(|v| v.get("include_usage"))
                                .and_then(|v| v.as_bool())
                                == Some(true);
                            if !has_include {
                                if let Some(obj) = parsed.as_object_mut() {
                                    let opts = obj
                                        .entry("stream_options")
                                        .or_insert_with(|| json!({}));
                                    if let Some(opts_obj) = opts.as_object_mut() {
                                        opts_obj.insert("include_usage".to_string(), json!(true));
                                        filter_usage_chunk = true;
                                    }
                                }
                            }
                        }
                        req_body = if filter_usage_chunk {
                            Some(serde_json::to_vec(&parsed).unwrap_or_else(|_| bytes.to_vec()))
                        } else {
                            Some(bytes.to_vec())
                        };
                    } else {
                        req_body = Some(bytes.to_vec());
                    }
                }
            }
            Err(_) => {
                let msg = format!("请求体超过上限（{}MB）", MAX_BODY_BYTES / 1024 / 1024);
                entry.http_status = Some(413);
                finish_entry(gen, entry, started_at, false, None, Some(msg.clone()));
                return error_response(413, &msg, protocol);
            }
        }
    }

    let reqwest_method = match reqwest::Method::from_bytes(method.as_str().as_bytes()) {
        Ok(m) => m,
        Err(e) => {
            let msg = e.to_string();
            entry.http_status = Some(400);
            finish_entry(gen, entry, started_at, false, None, Some(msg.clone()));
            return error_response(400, &msg, protocol);
        }
    };

    record_outbound(&final_url);
    let mut upstream_req = client().request(reqwest_method, &final_url);
    for (name, val) in &headers {
        let lower = name.as_str().to_ascii_lowercase();
        if DROP_REQUEST_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        upstream_req = upstream_req.header(name.clone(), val.clone());
    }
    match auth.style {
        AuthStyle::Bearer => {
            upstream_req = upstream_req.header(
                header::AUTHORIZATION,
                format!("Bearer {}", provider.api_key),
            );
        }
        AuthStyle::XApiKey => {
            upstream_req = upstream_req.header("x-api-key", &provider.api_key);
        }
        AuthStyle::ApiKey => {
            upstream_req = upstream_req.header("api-key", &provider.api_key);
        }
        AuthStyle::XGoogApiKey | AuthStyle::Query => {
            upstream_req = upstream_req.header("x-goog-api-key", &provider.api_key);
        }
    }
    if let Some(b) = req_body {
        upstream_req = upstream_req.body(b);
    }

    let secrets_owned = vec![provider.api_key.clone(), auth.key.clone()];
    let upstream_res = match tokio::time::timeout(
        Duration::from_millis(HEADERS_TIMEOUT_MS),
        upstream_req.send(),
    )
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            let refs: Vec<&str> = secrets_owned.iter().map(String::as_str).collect();
            let detail = mask_secrets(&e.to_string(), &refs);
            entry.http_status = Some(502);
            finish_entry(gen, entry, started_at, false, None, Some(detail.clone()));
            return error_response(
                502,
                &format!("转发至供应商「{}」失败：{detail}", provider.name),
                protocol,
            );
        }
        Err(_) => {
            let detail = "等待供应商响应头超时".to_string();
            entry.http_status = Some(504);
            finish_entry(gen, entry, started_at, false, None, Some(detail.clone()));
            return error_response(
                504,
                &format!("转发至供应商「{}」失败：{detail}", provider.name),
                protocol,
            );
        }
    };

    let status_code = upstream_res.status().as_u16();
    let failed = status_code >= 400;
    let content_type = upstream_res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let is_sse = content_type.to_ascii_lowercase().contains("text/event-stream");

    entry.http_status = Some(status_code);
    if is_sse {
        entry.state = "streaming".to_string();
    }
    if gen == log_generation() {
        update_relay_log(entry.clone());
    }

    let mut resp_builder = Response::builder()
        .status(StatusCode::from_u16(status_code).unwrap_or(StatusCode::BAD_GATEWAY));
    for (name, val) in upstream_res.headers() {
        let lower = name.as_str().to_ascii_lowercase();
        if DROP_RESPONSE_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(name.as_str().as_bytes()),
            HeaderValue::from_bytes(val.as_bytes()),
        ) {
            resp_builder = resp_builder.header(hn, hv);
        }
    }
    if is_sse {
        resp_builder = resp_builder.header("x-accel-buffering", "no");
    }

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(32);
    let protocol_owned = protocol.to_string();
    runtime::spawn(async move {
        let mut tally = UsageTally::default();
        let mut sse_buf = String::new();
        let mut parse_buf = Vec::<u8>::new();
        let mut parse_overflow = false;
        let mut client_gone = false;
        let mut stream_err: Option<String> = None;

        let mut byte_stream = upstream_res.bytes_stream();
        while let Some(item) = byte_stream.next().await {
            let chunk = match item {
                Ok(c) => c,
                Err(e) => {
                    stream_err = Some(e.to_string());
                    break;
                }
            };
            if is_sse {
                sse_buf.push_str(&String::from_utf8_lossy(&chunk));
                let mut complete_records = Vec::new();
                while let Some((end, sep)) = find_sse_boundary(&sse_buf) {
                    let rec = sse_buf[..end + sep].to_string();
                    sse_buf.drain(..end + sep);
                    complete_records.push(rec);
                }
                if !filter_usage_chunk {
                    if tx.send(Ok(chunk)).await.is_err() {
                        client_gone = true;
                        break;
                    }
                }
                for rec in complete_records {
                    let text = extract_sse_data(&rec);
                    let parsed = if !text.is_empty() && text != "[DONE]" {
                        serde_json::from_str::<Value>(&text).ok()
                    } else {
                        None
                    };
                    if let Some(ref val) = parsed {
                        absorb_event(&protocol_owned, &mut tally, val);
                    }
                    if filter_usage_chunk && !is_injected_usage_chunk(parsed.as_ref()) {
                        if tx.send(Ok(Bytes::from(rec))).await.is_err() {
                            client_gone = true;
                            break;
                        }
                    }
                }
                if client_gone {
                    break;
                }
            } else {
                if !parse_overflow {
                    if parse_buf.len() + chunk.len() > MAX_PARSE_BYTES {
                        parse_overflow = true;
                        parse_buf.clear();
                    } else {
                        parse_buf.extend_from_slice(&chunk);
                    }
                }
                if tx.send(Ok(chunk)).await.is_err() {
                    client_gone = true;
                    break;
                }
            }
        }

        if !client_gone && stream_err.is_none() {
            if is_sse {
                if !sse_buf.is_empty() {
                    if filter_usage_chunk {
                        let _ = tx.send(Ok(Bytes::from(sse_buf.clone()))).await;
                    }
                    let tail = extract_sse_data(&sse_buf);
                    if !tail.is_empty() && tail != "[DONE]" {
                        if let Ok(val) = serde_json::from_str::<Value>(&tail) {
                            absorb_event(&protocol_owned, &mut tally, &val);
                        }
                    }
                }
            } else if !parse_overflow && !parse_buf.is_empty() {
                if let Ok(val) = serde_json::from_slice::<Value>(&parse_buf) {
                    absorb_event(&protocol_owned, &mut tally, &val);
                } else if failed {
                    let text = String::from_utf8_lossy(&parse_buf).trim().to_string();
                    if !text.is_empty() {
                        tally.error = Some(text);
                    }
                }
            }
        }

        let refs: Vec<&str> = secrets_owned.iter().map(String::as_str).collect();
        if client_gone {
            entry.http_status = Some(499);
            finish_entry(
                gen,
                entry,
                started_at,
                false,
                Some(&tally),
                Some("客户端已断开连接".to_string()),
            );
            return;
        }
        if let Some(se) = stream_err {
            finish_entry(
                gen,
                entry,
                started_at,
                false,
                Some(&tally),
                Some(error_snippet(&se, &refs)),
            );
            return;
        }
        let ok = !failed && !(is_sse && tally.error.is_some());
        let err_msg = if ok {
            None
        } else if let Some(ref e) = tally.error {
            Some(error_snippet(e, &refs))
        } else {
            Some(format!("HTTP {status_code}"))
        };
        finish_entry(gen, entry, started_at, ok, Some(&tally), err_msg);
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    resp_builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| error_response(500, "响应构建失败", protocol))
}

async fn ide_route_handler(req: Request) -> Response {
    handle_ide_http("relay", req).await
}

fn build_router() -> Router {
    Router::new()
        .route("/", get(forward_request).options(forward_request))
        .route("/health", get(forward_request).options(forward_request))
        .route("/kiro-ide/{*rest}", any(ide_route_handler))
        .route("/v1/messages", post(forward_request).options(forward_request))
        .route(
            "/v1/messages/count_tokens",
            post(forward_request).options(forward_request),
        )
        .route(
            "/v1/chat/completions",
            post(forward_request).options(forward_request),
        )
        .route(
            "/v1/responses",
            post(forward_request).options(forward_request),
        )
        .route(
            "/v1/responses/{*rest}",
            any(forward_request),
        )
        .route(
            "/v1/models",
            get(forward_request)
                .post(forward_request)
                .options(forward_request),
        )
        .route("/v1/models/{*rest}", any(forward_request))
        .fallback(any(forward_request))
}

// ============ Lifecycle ============

pub fn init_relay_server() {
    init_relay_logs();
    let cfg = get_relay_server_config();
    if !cfg.disabled && has_relay_providers() {
        runtime::spawn(async {
            let _ = start_relay_server().await;
        });
    }
}

pub async fn ensure_relay_server() -> Result<RelayServerStatus, String> {
    if server_state().lock().unwrap().running {
        return Ok(relay_server_status());
    }
    start_relay_server().await
}

pub async fn start_relay_server() -> Result<RelayServerStatus, String> {
    let _guard = start_lock().lock().await;
    if server_state().lock().unwrap().closing {
        return Err("Application is shutting down".to_string());
    }
    let cfg = get_relay_server_config();
    if cfg.disabled {
        save_relay_server_config(crate::types::RelayServerConfig {
            port: cfg.port,
            disabled: false,
        });
    }
    if server_state().lock().unwrap().running {
        return Ok(relay_server_status());
    }

    let port = get_relay_server_config().port;
    let addr = format!("127.0.0.1:{port}");
    let listener = match TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            let msg = if e.kind() == std::io::ErrorKind::AddrInUse {
                format!("端口 {port} 已被占用")
            } else {
                e.to_string()
            };
            {
                let mut g = server_state().lock().unwrap();
                g.last_error = msg.clone();
                g.running = false;
            }
            log("warn", &format!("[Relay] 本机转发服务启动失败：{msg}"));
            push_status();
            return Err(msg);
        }
    };

    let cancel = CancellationToken::new();
    let shutdown_tok = cancel.clone();
    let (ready_tx, ready_rx) = oneshot::channel::<()>();

    let app = build_router();
    runtime::spawn(async move {
        let _ = ready_tx.send(());
        let serve = axum::serve(listener, app).with_graceful_shutdown(async move {
            shutdown_tok.cancelled().await;
        });
        if let Err(e) = serve.await {
            let mut g = server_state().lock().unwrap();
            if !g.closing {
                g.last_error = e.to_string();
                g.running = false;
                g.cancel = None;
                drop(g);
                log("warn", &format!("[Relay] 本机转发服务异常退出：{e}"));
                push_status();
            }
        }
    });
    let _ = ready_rx.await;

    {
        let mut g = server_state().lock().unwrap();
        if g.closing {
            cancel.cancel();
            return Err("Application is shutting down".to_string());
        }
        g.running = true;
        g.port = port;
        g.last_error.clear();
        g.cancel = Some(cancel);
    }
    ide_listening("relay", port);
    log(
        "info",
        &format!("[Relay] 本机转发服务已在 127.0.0.1:{port} 启动"),
    );
    push_status();
    Ok(relay_server_status())
}

pub fn stop_relay_server() {
    pause_ide("relay");
    flush_relay_logs();
    let cancel = {
        let mut g = server_state().lock().unwrap();
        g.running = false;
        g.cancel.take()
    };
    if let Some(tok) = cancel {
        tok.cancel();
        push_status();
    }
}

pub async fn disable_relay_server() {
    let _guard = start_lock().lock().await;
    let cfg = get_relay_server_config();
    save_relay_server_config(crate::types::RelayServerConfig {
        port: cfg.port,
        disabled: true,
    });
    {
        let mut g = server_state().lock().unwrap();
        g.last_error.clear();
    }
    stop_relay_server();
    push_status();
}

pub async fn set_relay_server_port(port: u16) -> Result<RelayServerStatus, String> {
    let cfg = get_relay_server_config();
    save_relay_server_config(crate::types::RelayServerConfig {
        port,
        disabled: cfg.disabled,
    });
    if cfg.disabled {
        return Ok(relay_server_status());
    }
    stop_relay_server();
    {
        let mut g = server_state().lock().unwrap();
        g.last_error.clear();
    }
    let _ = start_relay_server().await;
    Ok(relay_server_status())
}

pub fn shutdown_relay_sync() {
    let cancel = {
        let mut g = server_state().lock().unwrap();
        g.closing = true;
        g.running = false;
        g.cancel.take()
    };
    flush_relay_logs();
    if let Some(tok) = cancel {
        tok.cancel();
    }
}
