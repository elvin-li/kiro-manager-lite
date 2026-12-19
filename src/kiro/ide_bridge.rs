use crate::kiro::ide_models::local_catalog;
use crate::kiro::ide_protocol::{convert_ide_request, ide_frame, IdeStreamConverter};
use crate::net::client;
use axum::body::{to_bytes, Body};
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::time::Duration;
use uuid::Uuid;

const MAX_IDE_REQUEST_BYTES: usize = 32 * 1024 * 1024;
const MAX_MODELS_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct IdeDestination {
    pub key: String,
    pub protocol: String,
    pub model: String,
    pub max_output: Option<u64>,
    pub context_window: Option<u64>,
    pub local: bool,
    pub efforts: Option<Vec<String>>,
}

fn protocol_path(protocol: &str) -> &'static str {
    match protocol {
        "anthropic" => "/v1/messages",
        "responses" => "/v1/responses",
        _ => "/v1/chat/completions",
    }
}

fn fail_response(status: u16, message: &str) -> Response {
    let err_type = if status == 429 {
        "ThrottlingException"
    } else if status < 500 {
        "ValidationException"
    } else {
        "InternalServerException"
    };
    let body = serde_json::to_vec(&json!({
        "__type": err_type,
        "message": message,
    }))
    .unwrap_or_default();
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, "application/x-amz-json-1.0")
        .header("x-amzn-errortype", err_type)
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn send_models_response(catalog: Option<Value>, rpc: bool) -> Response {
    let Some(cat) = catalog else {
        return fail_response(503, "Kiro IDE model list unavailable");
    };
    let body = serde_json::to_vec(&cat).unwrap_or_default();
    let ct = if rpc {
        "application/x-amz-json-1.0"
    } else {
        "application/json"
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, ct)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

fn is_control_rpc(op: &str) -> bool {
    if let Some(rest) = op
        .strip_prefix("KiroControlPlaneService.")
        .or_else(|| op.strip_prefix("KiroControlPlaneBearerService."))
    {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    }
    false
}

fn is_rest_control_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let clean = lower.replace('-', "");
    matches!(
        clean.as_str(),
        "/getusagelimits" | "/getprofile" | "/listavailablemodels"
    )
}

fn is_rest_models_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.replace('-', "") == "/listavailablemodels"
}

fn is_runtime_passthrough_rpc(op: &str) -> bool {
    matches!(
        op,
        "KiroRuntimeService.GetFeatureConfiguration"
            | "KiroRuntimeService.InvokeMCP"
            | "KiroRuntimeService.InvokeMCPStream"
    )
}

fn is_generate_assistant_rpc(op: &str) -> bool {
    op.to_ascii_lowercase()
        .ends_with(".generateassistantresponse")
}

async fn forward_official<FC>(
    method: Method,
    headers: HeaderMap,
    body_bytes: Vec<u8>,
    region: &str,
    path_and_query: &str,
    service: &str,
    fallback_catalog: Option<&FC>,
) -> Response
where
    FC: Fn() -> Option<Value>,
{
    let rpc = !header_str(&headers, "x-amz-target").is_empty();
    let url = format!("https://{service}.{region}.kiro.dev{path_and_query}");
    let allow_headers = [
        "authorization",
        "content-type",
        "accept",
        "user-agent",
        "x-amz-user-agent",
        "x-amz-target",
        "x-amz-date",
        "x-amz-content-sha256",
        "tokentype",
    ];
    let timeout = Duration::from_secs(if fallback_catalog.is_some() { 15 } else { 120 });
    let mut req = client().request(method, &url).timeout(timeout);
    for name in allow_headers {
        if let Some(val) = headers.get(name) {
            req = req.header(name, val.clone());
        }
    }
    if fallback_catalog.is_some() {
        req = req.header(header::ACCEPT_ENCODING, "identity");
    }
    if !body_bytes.is_empty() {
        req = req.body(body_bytes);
    }

    let res = match req.send().await {
        Ok(r) => r,
        Err(_) => {
            if let Some(fb) = fallback_catalog {
                return send_models_response(fb(), rpc);
            }
            return fail_response(502, "Kiro service unavailable");
        }
    };

    let status = res.status().as_u16();
    if let Some(fb) = fallback_catalog {
        if status == 200 {
            match res.bytes().await {
                Ok(raw) if raw.len() <= MAX_MODELS_BYTES => {
                    if let Ok(parsed) = serde_json::from_slice::<Value>(&raw) {
                        if let Ok(renamed) = local_catalog(parsed) {
                            return send_models_response(Some(renamed), rpc);
                        }
                    }
                }
                _ => {}
            }
            return send_models_response(fb(), rpc);
        }
        if status >= 500 {
            return send_models_response(fb(), rpc);
        }
    }

    let mut builder = Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY));
    for key in [
        "content-type",
        "content-encoding",
        "x-amzn-errortype",
        "x-amzn-requestid",
    ] {
        if let Some(val) = res.headers().get(key) {
            builder = builder.header(key, val.clone());
        }
    }
    let stream = res.bytes_stream();
    builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| fail_response(502, "Kiro service unavailable"))
}

async fn handle_chat<FD>(
    body_bytes: Vec<u8>,
    local_port: u16,
    resolve_dest: FD,
) -> Response
where
    FD: Fn(&str) -> Option<IdeDestination>,
{
    let input: Value = match serde_json::from_slice(&body_bytes) {
        Ok(v) => v,
        Err(_) => return fail_response(400, "Invalid Kiro conversation"),
    };
    let state = match input.get("conversationState").and_then(|v| v.as_object()) {
        Some(s) => s,
        None => return fail_response(400, "Invalid Kiro conversation"),
    };
    let user = match state
        .get("currentMessage")
        .and_then(|v| v.get("userInputMessage"))
        .and_then(|v| v.as_object())
    {
        Some(u) => u,
        None => return fail_response(400, "Invalid Kiro conversation"),
    };
    let conversation_id = state
        .get("conversationId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let requested_model = user.get("modelId").and_then(|v| v.as_str()).unwrap_or("");
    let Some(dest) = resolve_dest(requested_model) else {
        return fail_response(503, "Kiro IDE proxy destination unavailable");
    };
    if dest.key.is_empty() || dest.model.is_empty() {
        return fail_response(503, "Kiro IDE proxy destination unavailable");
    }

    let converted = match convert_ide_request(
        &input,
        &dest.protocol,
        &dest.model,
        dest.max_output.unwrap_or(0),
        dest.local,
        dest.efforts.as_deref(),
    ) {
        Ok(v) => v,
        Err(_) => return fail_response(400, "Invalid Kiro conversation"),
    };
    let req_body = serde_json::to_vec(&converted).unwrap_or_default();
    let target_url = format!("http://127.0.0.1:{local_port}{}", protocol_path(&dest.protocol));

    let local_http = reqwest::Client::builder()
        .no_proxy()
        .http1_only()
        .timeout(Duration::from_secs(300))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let mut req = local_http
        .post(&target_url)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "text/event-stream");
    if dest.protocol == "anthropic" {
        req = req
            .header("x-api-key", &dest.key)
            .header("anthropic-version", "2023-06-01");
    } else {
        req = req.header(header::AUTHORIZATION, format!("Bearer {}", dest.key));
    }

    let upstream = match req.body(req_body).send().await {
        Ok(r) => r,
        Err(e) => return fail_response(502, &format!("Kiro IDE proxy stream failed: {e}")),
    };

    let status = upstream.status().as_u16();
    let ct = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if status != 200 || !ct.to_ascii_lowercase().contains("text/event-stream") {
        let code = if status >= 400 { status } else { 502 };
        return fail_response(
            code,
            &format!("Kiro IDE proxy expected a stream. Upstream HTTP {status}"),
        );
    }

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(32);
    let protocol = dest.protocol.clone();
    let context_window = dest.context_window.unwrap_or(0);
    tokio::spawn(async move {
        let init_frame = ide_frame(
            "initial-response",
            &json!({ "conversationId": conversation_id }),
            false,
        );
        if tx.send(Ok(bytes::Bytes::from(init_frame))).await.is_err() {
            return;
        }
        let mut converter = IdeStreamConverter::new(&protocol, context_window);
        let mut byte_stream = upstream.bytes_stream();
        while let Some(item) = byte_stream.next().await {
            let chunk = match item {
                Ok(c) => c,
                Err(e) => {
                    let err_frame = ide_frame(
                        "internalServerException",
                        &json!({ "message": e.to_string() }),
                        true,
                    );
                    let _ = tx.send(Ok(bytes::Bytes::from(err_frame))).await;
                    return;
                }
            };
            match converter.push_chunk(&chunk) {
                Ok(frames) => {
                    for f in frames {
                        if tx.send(Ok(bytes::Bytes::from(f))).await.is_err() {
                            return;
                        }
                    }
                }
                Err(e) => {
                    let err_frame = ide_frame(
                        "internalServerException",
                        &json!({ "message": e }),
                        true,
                    );
                    let _ = tx.send(Ok(bytes::Bytes::from(err_frame))).await;
                    return;
                }
            }
        }
        match converter.finish() {
            Ok(frames) => {
                for f in frames {
                    if tx.send(Ok(bytes::Bytes::from(f))).await.is_err() {
                        return;
                    }
                }
            }
            Err(e) => {
                let err_frame = ide_frame(
                    "internalServerException",
                    &json!({ "message": e }),
                    true,
                );
                let _ = tx.send(Ok(bytes::Bytes::from(err_frame))).await;
            }
        }
    });

    let body_stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/vnd.amazon.eventstream")
        .header("x-amzn-requestid", Uuid::new_v4().to_string())
        .body(Body::from_stream(body_stream))
        .unwrap_or_else(|_| fail_response(502, "Kiro IDE proxy stream interrupted"));
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    resp
}

pub async fn handle_ide_request<FC, FD>(
    req: Request,
    route: &str,
    region: &str,
    control: Option<&str>,
    local_port: u16,
    read_catalog: FC,
    resolve_dest: FD,
) -> Response
where
    FC: Fn() -> Option<Value>,
    FD: Fn(&str) -> Option<IdeDestination>,
{
    let (parts, body) = req.into_parts();
    let method = parts.method;
    let headers = parts.headers;
    let uri = parts.uri;
    let raw_path = uri.path().trim_end_matches('/');
    let query = uri
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let operation = header_str(&headers, "x-amz-target").to_string();
    let host = header_str(&headers, "host");
    let expected_host = format!("127.0.0.1:{local_port}");

    if !matches!(region, "us-east-1" | "eu-central-1")
        || headers.get("origin").is_some()
        || host != expected_host
    {
        return fail_response(403, "Kiro IDE route unavailable");
    }

    let sub_path = raw_path
        .strip_prefix(route)
        .filter(|s| !s.is_empty())
        .unwrap_or("/");

    if let Some(ctrl_mode) = control {
        let rpc = method == Method::POST && sub_path == "/" && is_control_rpc(&operation);
        let rest = operation.is_empty() && method == Method::GET;
        let is_models = (rpc && operation.ends_with(".ListAvailableModels"))
            || (rest && is_rest_models_path(sub_path));
        if is_models && ctrl_mode == "relay" {
            return send_models_response(read_catalog(), rpc);
        }
        if rpc || (rest && is_rest_control_path(sub_path)) {
            let body_bytes = to_bytes(body, MAX_IDE_REQUEST_BYTES)
                .await
                .map(|b| b.to_vec())
                .unwrap_or_default();
            let path_q = format!("{sub_path}{query}");
            let fb = if is_models { Some(&read_catalog) } else { None };
            return forward_official(method, headers, body_bytes, region, &path_q, "management", fb)
                .await;
        }
        return fail_response(400, "Unsupported Kiro control operation");
    }

    if method == Method::POST && sub_path == "/" && is_runtime_passthrough_rpc(&operation) {
        let body_bytes = to_bytes(body, MAX_IDE_REQUEST_BYTES)
            .await
            .map(|b| b.to_vec())
            .unwrap_or_default();
        return forward_official(
            method,
            headers,
            body_bytes,
            region,
            "/",
            "runtime",
            None::<&FC>,
        )
        .await;
    }

    if operation.is_empty()
        && ((method == Method::POST && matches!(sub_path, "/mcp" | "/mcp/stream"))
            || (method == Method::GET && sub_path == "/featureConfiguration"))
    {
        let body_bytes = to_bytes(body, MAX_IDE_REQUEST_BYTES)
            .await
            .map(|b| b.to_vec())
            .unwrap_or_default();
        return forward_official(
            method,
            headers,
            body_bytes,
            region,
            sub_path,
            "runtime",
            None::<&FC>,
        )
        .await;
    }

    let is_chat = method == Method::POST
        && (sub_path == "/generateAssistantResponse"
            || (sub_path == "/" && is_generate_assistant_rpc(&operation)));
    if !is_chat {
        return fail_response(400, "Unsupported Kiro Runtime operation");
    }

    let body_bytes = match to_bytes(body, MAX_IDE_REQUEST_BYTES).await {
        Ok(b) => b.to_vec(),
        Err(_) => return fail_response(413, "Kiro request too large"),
    };
    handle_chat(body_bytes, local_port, resolve_dest).await
}
