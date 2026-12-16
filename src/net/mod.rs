pub mod event_stream;
pub mod outbound_log;

use crate::logging::log;
use crate::net::outbound_log::record_outbound;
use reqwest::{Client, Proxy};
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const DEFAULT_KEEP_ALIVE_SECS: u64 = 60;

struct NetState {
    keep_alive_secs: u64,
    proxy_enabled: bool,
    proxy_url: String,
    proxy_configured_once: bool,
    client: Client,
}

static NET: OnceLock<RwLock<NetState>> = OnceLock::new();

pub fn normalize_proxy_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.contains("://") {
        return trimmed.to_string();
    }
    if let Some((scheme, rest)) = trimmed.split_once(':') {
        let valid_scheme = !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
        // Only treat as scheme:rest if rest doesn't start with digits only (which is host:port!)
        let is_port = !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
        if valid_scheme && !is_port {
            let cleaned = rest.trim_start_matches('/');
            return format!("{scheme}://{cleaned}");
        }
    }
    format!("http://{trimmed}")
}

fn effective_proxy_url(proxy_enabled: bool, proxy_url: &str) -> Option<String> {
    if proxy_enabled && !proxy_url.is_empty() {
        return Some(proxy_url.to_string());
    }
    for key in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
        if let Ok(val) = std::env::var(key) {
            let norm = normalize_proxy_url(&val);
            if !norm.is_empty() {
                return Some(norm);
            }
        }
    }
    None
}

fn build_client(keep_alive_secs: u64, proxy_enabled: bool, proxy_url: &str) -> Client {
    let mut builder = Client::builder()
        .http1_only()
        .pool_idle_timeout(Duration::from_secs(keep_alive_secs.min(30)))
        .pool_max_idle_per_host(2);

    if let Some(target) = effective_proxy_url(proxy_enabled, proxy_url) {
        match Proxy::all(&target) {
            Ok(proxy) => {
                builder = builder.proxy(proxy);
            }
            Err(e) => {
                log("warn", &format!("[Net] invalid proxy url {target}: {e}"));
                builder = builder.no_proxy();
            }
        }
    } else {
        builder = builder.no_proxy();
    }

    builder.build().unwrap_or_else(|_| Client::new())
}

fn net_state() -> &'static RwLock<NetState> {
    NET.get_or_init(|| {
        RwLock::new(NetState {
            keep_alive_secs: DEFAULT_KEEP_ALIVE_SECS,
            proxy_enabled: false,
            proxy_url: String::new(),
            proxy_configured_once: false,
            client: build_client(DEFAULT_KEEP_ALIVE_SECS, false, ""),
        })
    })
}

pub fn client() -> Client {
    net_state().read().unwrap().client.clone()
}

pub fn set_keep_alive(seconds: u64) {
    let secs = if seconds > 0 {
        seconds
    } else {
        DEFAULT_KEEP_ALIVE_SECS
    };
    let mut g = net_state().write().unwrap();
    if g.keep_alive_secs == secs {
        return;
    }
    g.keep_alive_secs = secs;
    g.client = build_client(secs, g.proxy_enabled, &g.proxy_url);
    log("info", &format!("[Net] keep-alive → {secs}s"));
}

pub fn set_proxy_config(enabled: bool, url: &str) {
    let normalized = normalize_proxy_url(url);
    let mut g = net_state().write().unwrap();
    if g.proxy_configured_once && g.proxy_enabled == enabled && g.proxy_url == normalized {
        return;
    }
    g.proxy_configured_once = true;
    g.proxy_enabled = enabled;
    g.proxy_url = normalized.clone();
    g.client = build_client(g.keep_alive_secs, enabled, &normalized);
    if enabled {
        log("info", &format!("[Net] proxy enabled → {normalized}"));
    } else {
        log("info", "[Net] proxy disabled");
    }
}

#[derive(Debug, Clone)]
pub struct HttpResponseData {
    pub ok: bool,
    pub status: u16,
    pub url: String,
    pub headers: HashMap<String, String>,
    pub set_cookies: Vec<String>,
    pub body: Vec<u8>,
}

impl HttpResponseData {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json<T: DeserializeOwned>(&self) -> Result<T, String> {
        serde_json::from_slice(&self.body).map_err(|e| e.to_string())
    }
}

pub async fn http_request(
    url: &str,
    method: &str,
    headers: &[(&str, &str)],
    body: Option<Vec<u8>>,
    timeout_ms: Option<u64>,
) -> Result<HttpResponseData, String> {
    record_outbound(url);
    let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
    let mut req = client()
        .request(m, url)
        .timeout(Duration::from_millis(timeout_ms.unwrap_or(30_000)));
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    if let Some(b) = body {
        req = req.body(b);
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    let status = res.status().as_u16();
    let ok = res.status().is_success();
    let final_url = res.url().to_string();

    let mut hdr_map = HashMap::new();
    let mut set_cookies = Vec::new();
    for (k, v) in res.headers().iter() {
        let name = k.as_str().to_lowercase();
        let val = v.to_str().unwrap_or("").to_string();
        if name == "set-cookie" {
            set_cookies.push(val.clone());
        }
        hdr_map.insert(name, val);
    }
    let bytes = res.bytes().await.map_err(|e| e.to_string())?.to_vec();
    Ok(HttpResponseData {
        ok,
        status,
        url: final_url,
        headers: hdr_map,
        set_cookies,
        body: bytes,
    })
}

pub async fn http_stream(
    url: &str,
    method: &str,
    headers: &[(&str, &str)],
    body: Option<Vec<u8>>,
    connect_timeout_ms: u64,
    cancel: Option<CancellationToken>,
) -> Result<reqwest::Response, String> {
    record_outbound(url);
    let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
    let mut req = client().request(m, url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    if let Some(b) = body {
        req = req.body(b);
    }

    let send_fut = req.send();
    let timeout_fut = tokio::time::sleep(Duration::from_millis(connect_timeout_ms));

    let res = match cancel {
        Some(tok) => {
            tokio::select! {
                _ = tok.cancelled() => return Err("已取消".to_string()),
                _ = timeout_fut => return Err("连接超时".to_string()),
                r = send_fut => r.map_err(|e| e.to_string())?,
            }
        }
        None => {
            tokio::select! {
                _ = timeout_fut => return Err("连接超时".to_string()),
                r = send_fut => r.map_err(|e| e.to_string())?,
            }
        }
    };
    Ok(res)
}
