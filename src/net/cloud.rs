//! 云端转发传输层：支持 relay（双层 TLS）与 direct（X25519 + AES-256-GCM 加密通道）。
//!
//! - 外层经 HTTP/1.1 Upgrade 建立到 `/v1/tunnel/<route>` 的隧道，仅暴露服务与区域代号。
//! - `relay`：在隧道内与目标 Kiro 域名建立第二层 TLS（SNI = 目标域名），中继只转发密文。
//! - `direct`：在隧道内使用后端静态 X25519 公钥协商临时会话密钥，支持会话级令牌代刷。
//! - 官方三条节点（`kiro.life`、`kiro.mom`、`kiro.bar`）仅在连接/握手失败时自动容灾切换，
//!   绝不在收到 Kiro HTTP 响应后重试，自定义地址不参与容灾。

use crate::net::direct_channel::{parse_server_key, DirectChannel};
use crate::net::direct_renewal::{
    accept_direct_renewal, direct_session_headers, import_operation, DIRECT_RENEWED_HEADER,
};
use crate::net::outbound_log::record_outbound;
use crate::net::{current_proxy_url, HttpResponseData};
use crate::store::normalize_cloud_origin;
use crate::types::{CloudTestResult, CLOUD_PRESETS};
use crate::utils::now_ms;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper::header::{HeaderName, HeaderValue, CONNECTION, HOST};
use hyper::{Method, Request, Uri};
use hyper_util::rt::TokioIo;
use regex::Regex;
use reqwest::redirect::Policy;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_util::sync::CancellationToken;
use url::Url;

pub const CLOUD_PROTOCOL: &str = "kiro-tls-v1";
pub const DIRECT_PROTOCOL: &str = "kiro-direct-v1";
pub const DIRECT_MODE: &str = "direct-v1";
pub const CLOUD_TEST_FAILED: &str = "CLOUD_TEST_FAILED";

const INFO_TTL_MS: i64 = 3_600_000;
const DOWN_COOLDOWN_MS: i64 = 60_000;
const MODE_TIMEOUT_SECS: u64 = 12;
const TUNNEL_TIMEOUT_SECS: u64 = 12;
const INNER_TLS_TIMEOUT_SECS: u64 = 10;
const MAX_HEADER_BYTES: usize = 16 * 1024;

/// 官方预设的已知传输模式；自定义地址返回 `"custom"`。
pub fn cloud_mode(origin: &str) -> &'static str {
    for (preset, mode) in CLOUD_PRESETS {
        if *preset == origin {
            return mode;
        }
    }
    "custom"
}

/// 某地址当前生效的传输模式：预设用已知模式，自定义用探测后持久化的模式，缺失按 `"relay"`。
pub fn active_cloud_mode(url: &str, custom_modes: &HashMap<String, String>) -> &'static str {
    let preset = cloud_mode(url);
    if preset != "custom" {
        return preset;
    }
    match custom_modes.get(url).map(String::as_str) {
        Some("direct") => "direct",
        _ => "relay",
    }
}

/// 将 Kiro 上游域名映射为隧道路由段（外层仅包含服务与区域代号）。
pub fn cloud_route(hostname: &str) -> Option<String> {
    if hostname == "app.kiro.dev" {
        return Some("portal".to_string());
    }
    if hostname == "prod.us-east-1.auth.desktop.kiro.dev" {
        return Some("auth".to_string());
    }
    static AWS_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(oidc|q|codewhisperer)\.([a-z]{2}-[a-z]+-\d)\.amazonaws\.com$").unwrap()
    });
    static KIRO_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(management|runtime)\.([a-z]{2}-[a-z]+-\d)\.kiro\.dev$").unwrap()
    });
    if let Some(caps) = AWS_RE.captures(hostname) {
        return Some(format!("{}/{}", &caps[1], &caps[2]));
    }
    if let Some(caps) = KIRO_RE.captures(hostname) {
        return Some(format!("{}/{}", &caps[1], &caps[2]));
    }
    None
}

/// 连接时已解析出的模式与（直连所需的）后端 X25519 公钥。
#[derive(Debug, Clone)]
pub struct CloudInfo {
    pub mode: String,
    pub key: Option<[u8; 32]>,
    pub public_key: Option<String>,
}

/// 仅在连接/握手/模式校验失败时返回，触发官方节点容灾切换。
#[derive(Debug, Clone)]
pub struct CloudConnectionError(pub String);

impl fmt::Display for CloudConnectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CloudConnectionError {}

fn unavailable_err(origin: &str, detail: impl fmt::Display) -> CloudConnectionError {
    CloudConnectionError(format!("云端节点不可用 ({origin}): {detail}"))
}

#[derive(Clone)]
struct CachedInfo {
    info: CloudInfo,
    at_ms: i64,
}

static INFO_CACHE: OnceLock<Mutex<HashMap<String, CachedInfo>>> = OnceLock::new();
static DOWN_UNTIL: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();

fn info_cache() -> &'static Mutex<HashMap<String, CachedInfo>> {
    INFO_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn down_until() -> &'static Mutex<HashMap<String, i64>> {
    DOWN_UNTIL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn mark_down(origin: &str) {
    if let Ok(mut g) = down_until().lock() {
        g.insert(origin.to_string(), now_ms() + DOWN_COOLDOWN_MS);
    }
}

fn clear_down(origin: &str) {
    if let Ok(mut g) = down_until().lock() {
        g.remove(origin);
    }
}

/// 容灾候选列表：仅官方三条节点参与，按所选节点环形排列；冷却中的节点排到最后。
fn cloud_candidates(origin: &str) -> Vec<String> {
    let presets: Vec<&str> = CLOUD_PRESETS.iter().map(|(u, _)| *u).collect();
    let Some(idx) = presets.iter().position(|u| *u == origin) else {
        return vec![origin.to_string()];
    };
    let now = now_ms();
    let down_snapshot = down_until().lock().map(|g| g.clone()).unwrap_or_default();
    let mut ordered: Vec<String> = presets[idx..]
        .iter()
        .chain(presets[..idx].iter())
        .map(|s| (*s).to_string())
        .collect();
    ordered.sort_by_key(|u| if down_snapshot.get(u).copied().unwrap_or(0) > now { 1u8 } else { 0u8 });
    ordered
}

fn tls_connector() -> TlsConnector {
    static CONNECTOR: OnceLock<TlsConnector> = OnceLock::new();
    CONNECTOR
        .get_or_init(|| {
            let mut roots = RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("valid TLS protocol versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
            TlsConnector::from(Arc::new(config))
        })
        .clone()
}

fn mode_http_client() -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .http1_only()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(MODE_TIMEOUT_SECS));
    if let Some(target) = current_proxy_url() {
        if let Ok(proxy) = reqwest::Proxy::all(&target) {
            builder = builder.proxy(proxy);
        } else {
            builder = builder.no_proxy();
        }
    } else {
        builder = builder.no_proxy();
    }
    builder.build().unwrap_or_else(|_| reqwest::Client::new())
}

#[derive(Deserialize)]
struct ModeResponse {
    mode: Option<String>,
    key: Option<String>,
}

async fn fetch_mode(origin: &str) -> Result<CloudInfo, String> {
    let url = format!("{origin}/v1/mode");
    record_outbound(&url);
    let res = mode_http_client()
        .get(&url)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Ok(CloudInfo {
            mode: "relay".to_string(),
            key: None,
            public_key: None,
        });
    }
    let data: ModeResponse = res.json().await.map_err(|e| e.to_string())?;
    match data.mode.as_deref() {
        Some("direct") | Some(DIRECT_MODE) => {
            let key_str = data
                .key
                .ok_or_else(|| "Missing direct key".to_string())?;
            let raw = parse_server_key(&key_str)?;
            Ok(CloudInfo {
                mode: "direct".to_string(),
                key: Some(raw),
                public_key: Some(key_str),
            })
        }
        _ => Ok(CloudInfo {
            mode: "relay".to_string(),
            key: None,
            public_key: None,
        }),
    }
}

async fn resolve_cloud_info(
    origin: &str,
    custom_modes: &HashMap<String, String>,
) -> Result<CloudInfo, String> {
    let now = now_ms();
    if let Ok(g) = info_cache().lock() {
        if let Some(entry) = g.get(origin) {
            if now - entry.at_ms < INFO_TTL_MS {
                return Ok(entry.info.clone());
            }
        }
    }
    // 已知为 relay 时直接返回，避免额外请求 /v1/mode。
    if active_cloud_mode(origin, custom_modes) != "direct" {
        return Ok(CloudInfo {
            mode: "relay".to_string(),
            key: None,
            public_key: None,
        });
    }
    let info = fetch_mode(origin).await?;
    if info.mode == "direct" {
        if let Ok(mut g) = info_cache().lock() {
            g.insert(
                origin.to_string(),
                CachedInfo {
                    info: info.clone(),
                    at_ms: now_ms(),
                },
            );
        }
    }
    Ok(info)
}

/// 探测云端地址的传输模式与直连公钥（请求 `<origin>/v1/mode`）。
pub async fn probe_cloud_mode(origin: &str) -> CloudTestResult {
    let Some(norm) = normalize_cloud_origin(origin) else {
        return CloudTestResult {
            ok: false,
            origin: origin.to_string(),
            mode: None,
            latency_ms: None,
            error: Some("无效的 HTTPS 云端地址".to_string()),
            public_key: None,
        };
    };
    let start = Instant::now();
    match fetch_mode(&norm).await {
        Ok(info) => {
            if let Ok(mut g) = info_cache().lock() {
                g.insert(
                    norm.clone(),
                    CachedInfo {
                        info: info.clone(),
                        at_ms: now_ms(),
                    },
                );
            }
            CloudTestResult {
                ok: true,
                origin: norm,
                mode: Some(info.mode),
                latency_ms: Some(start.elapsed().as_millis() as i64),
                error: None,
                public_key: info.public_key,
            }
        }
        Err(e) => CloudTestResult {
            ok: false,
            origin: norm,
            mode: None,
            latency_ms: None,
            error: Some(e),
            public_key: None,
        },
    }
}

/// 统一异步字节流抽象（TCP / TLS / 代理隧道）。
trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncStream for T {}
type BoxStream = Box<dyn AsyncStream>;

/// 将读取 HTTP Upgrade / CONNECT 响应头时多读的字节保留给上层隧道。
struct PrefixedStream<S> {
    prefix: Vec<u8>,
    pos: usize,
    inner: S,
}

impl<S: AsyncRead + Unpin> AsyncRead for PrefixedStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.pos < self.prefix.len() {
            let remaining = self.prefix.len() - self.pos;
            let n = remaining.min(buf.remaining());
            buf.put_slice(&self.prefix[self.pos..self.pos + n]);
            self.pos += n;
            if self.pos == self.prefix.len() {
                self.prefix.clear();
                self.pos = 0;
            }
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PrefixedStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn read_http_head<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<(String, Vec<(String, String)>, Vec<u8>), String> {
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 2048];
    let end_pos = loop {
        if let Some(idx) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break idx;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err("Response header too large".to_string());
        }
        let n = stream.read(&mut tmp).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("Connection closed before response headers".to_string());
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let head = String::from_utf8_lossy(&buf[..end_pos]).into_owned();
    let leftover = buf[end_pos + 4..].to_vec();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default().to_string();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    Ok((status_line, headers, leftover))
}

fn parse_status_code(status_line: &str) -> Option<u16> {
    let mut parts = status_line.split_whitespace();
    let version = parts.next()?;
    if !version.starts_with("HTTP/1.") {
        return None;
    }
    parts.next()?.parse().ok()
}

async fn connect_via_http_proxy(
    proxy_url: &Url,
    target_host: &str,
    target_port: u16,
) -> Result<BoxStream, String> {
    let proxy_host = proxy_url
        .host_str()
        .ok_or_else(|| "Invalid proxy host".to_string())?;
    let proxy_is_tls = proxy_url.scheme().eq_ignore_ascii_case("https");
    let proxy_port = proxy_url
        .port()
        .unwrap_or(if proxy_is_tls { 443 } else { 80 });

    let tcp = TcpStream::connect((proxy_host, proxy_port))
        .await
        .map_err(|e| format!("Proxy TCP connect failed: {e}"))?;
    let _ = tcp.set_nodelay(true);

    let mut proxy_stream: BoxStream = if proxy_is_tls {
        let sni = ServerName::try_from(proxy_host.to_string())
            .map_err(|_| "Invalid proxy TLS server name".to_string())?;
        let tls = tls_connector()
            .connect(sni, tcp)
            .await
            .map_err(|e| format!("Proxy TLS handshake failed: {e}"))?;
        Box::new(tls)
    } else {
        Box::new(tcp)
    };

    let mut req = format!(
        "CONNECT {target_host}:{target_port} HTTP/1.1\r\nHost: {target_host}:{target_port}\r\n"
    );
    if !proxy_url.username().is_empty() || proxy_url.password().is_some() {
        let creds = format!(
            "{}:{}",
            proxy_url.username(),
            proxy_url.password().unwrap_or("")
        );
        req.push_str(&format!(
            "Proxy-Authorization: Basic {}\r\n",
            BASE64_STANDARD.encode(creds.as_bytes())
        ));
    }
    req.push_str("\r\n");

    proxy_stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("Proxy CONNECT write failed: {e}"))?;
    proxy_stream
        .flush()
        .await
        .map_err(|e| format!("Proxy CONNECT flush failed: {e}"))?;

    let (status_line, _, leftover) = read_http_head(&mut proxy_stream).await?;
    let code = parse_status_code(&status_line).unwrap_or(0);
    if code != 200 {
        return Err(format!("Proxy CONNECT failed: {status_line}"));
    }
    Ok(Box::new(PrefixedStream {
        prefix: leftover,
        pos: 0,
        inner: proxy_stream,
    }))
}

async fn connect_via_socks5(
    proxy_url: &Url,
    target_host: &str,
    target_port: u16,
) -> Result<BoxStream, String> {
    let proxy_host = proxy_url
        .host_str()
        .ok_or_else(|| "Invalid SOCKS5 host".to_string())?;
    let proxy_port = proxy_url.port().unwrap_or(1080);

    let mut tcp = TcpStream::connect((proxy_host, proxy_port))
        .await
        .map_err(|e| format!("SOCKS5 connect failed: {e}"))?;
    let _ = tcp.set_nodelay(true);

    let has_auth = !proxy_url.username().is_empty() || proxy_url.password().is_some();
    if has_auth {
        tcp.write_all(&[0x05, 0x02, 0x00, 0x02])
            .await
            .map_err(|e| e.to_string())?;
    } else {
        tcp.write_all(&[0x05, 0x01, 0x00])
            .await
            .map_err(|e| e.to_string())?;
    }
    let mut choice = [0u8; 2];
    tcp.read_exact(&mut choice).await.map_err(|e| e.to_string())?;
    if choice[0] != 0x05 {
        return Err("Invalid SOCKS5 greeting response".to_string());
    }
    match choice[1] {
        0x00 => {}
        0x02 if has_auth => {
            let user = proxy_url.username().as_bytes();
            let pass = proxy_url.password().unwrap_or("").as_bytes();
            if user.len() > 255 || pass.len() > 255 {
                return Err("SOCKS5 credentials too long".to_string());
            }
            let mut auth = Vec::with_capacity(3 + user.len() + pass.len());
            auth.push(0x01);
            auth.push(user.len() as u8);
            auth.extend_from_slice(user);
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass);
            tcp.write_all(&auth).await.map_err(|e| e.to_string())?;
            let mut auth_resp = [0u8; 2];
            tcp.read_exact(&mut auth_resp)
                .await
                .map_err(|e| e.to_string())?;
            if auth_resp[1] != 0x00 {
                return Err("SOCKS5 authentication failed".to_string());
            }
        }
        _ => return Err("SOCKS5 auth method rejected".to_string()),
    }

    let host_bytes = target_host.as_bytes();
    if host_bytes.len() > 255 {
        return Err("Target hostname too long for SOCKS5".to_string());
    }
    let mut req = Vec::with_capacity(7 + host_bytes.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00, 0x03, host_bytes.len() as u8]);
    req.extend_from_slice(host_bytes);
    req.extend_from_slice(&target_port.to_be_bytes());
    tcp.write_all(&req).await.map_err(|e| e.to_string())?;

    let mut head = [0u8; 4];
    tcp.read_exact(&mut head).await.map_err(|e| e.to_string())?;
    if head[0] != 0x05 || head[1] != 0x00 {
        return Err(format!("SOCKS5 connect rejected: code {}", head[1]));
    }
    match head[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            tcp.read_exact(&mut skip).await.map_err(|e| e.to_string())?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            tcp.read_exact(&mut len).await.map_err(|e| e.to_string())?;
            let mut skip = vec![0u8; len[0] as usize + 2];
            tcp.read_exact(&mut skip).await.map_err(|e| e.to_string())?;
        }
        0x04 => {
            let mut skip = [0u8; 18];
            tcp.read_exact(&mut skip).await.map_err(|e| e.to_string())?;
        }
        _ => return Err("Invalid SOCKS5 address type".to_string()),
    }
    Ok(Box::new(tcp))
}

async fn connect_outer_tls(origin_host: &str, origin_port: u16) -> Result<BoxStream, String> {
    let raw_stream: BoxStream = if let Some(proxy_str) = current_proxy_url() {
        let proxy_url = Url::parse(&proxy_str).map_err(|e| format!("Invalid proxy URL: {e}"))?;
        let scheme = proxy_url.scheme().to_ascii_lowercase();
        if scheme == "socks5" || scheme == "socks5h" || scheme == "socks" {
            connect_via_socks5(&proxy_url, origin_host, origin_port).await?
        } else {
            connect_via_http_proxy(&proxy_url, origin_host, origin_port).await?
        }
    } else {
        let tcp = TcpStream::connect((origin_host, origin_port))
            .await
            .map_err(|e| format!("TCP connect failed: {e}"))?;
        let _ = tcp.set_nodelay(true);
        Box::new(tcp)
    };

    let sni = ServerName::try_from(origin_host.to_string())
        .map_err(|_| "Invalid cloud TLS server name".to_string())?;
    let tls = tls_connector()
        .connect(sni, raw_stream)
        .await
        .map_err(|e| format!("Outer TLS handshake failed: {e}"))?;
    Ok(Box::new(tls))
}

async fn open_cloud_stream(
    origin: &str,
    target_host: &str,
    operation: &str,
    info: &CloudInfo,
) -> Result<BoxStream, CloudConnectionError> {
    let route = cloud_route(target_host)
        .ok_or_else(|| unavailable_err(origin, "Unsupported Kiro endpoint"))?;
    let origin_url = Url::parse(origin).map_err(|e| unavailable_err(origin, e))?;
    let origin_host = origin_url
        .host_str()
        .ok_or_else(|| unavailable_err(origin, "Missing host"))?;
    let origin_port = origin_url.port().unwrap_or(443);
    let host_header = if origin_port == 443 {
        origin_host.to_string()
    } else {
        format!("{origin_host}:{origin_port}")
    };

    let tunnel_url = format!("{origin}/v1/tunnel/{route}");
    record_outbound(&tunnel_url);

    let direct = info.mode == "direct";
    let protocol = if direct {
        DIRECT_PROTOCOL
    } else {
        CLOUD_PROTOCOL
    };

    let handshake = async {
        let mut outer = connect_outer_tls(origin_host, origin_port).await?;
        let mut upgrade_req = format!(
            "GET /v1/tunnel/{route} HTTP/1.1\r\n\
             Host: {host_header}\r\n\
             Connection: Upgrade\r\n\
             Upgrade: {protocol}\r\n\
             x-kiro-operation: {operation}\r\n"
        );
        if direct {
            upgrade_req.push_str(&format!("x-kiro-cloud-mode: {DIRECT_MODE}\r\n"));
        }
        upgrade_req.push_str("\r\n");

        outer
            .write_all(upgrade_req.as_bytes())
            .await
            .map_err(|e| format!("Upgrade write failed: {e}"))?;
        outer
            .flush()
            .await
            .map_err(|e| format!("Upgrade flush failed: {e}"))?;

        let (status_line, resp_headers, leftover) = read_http_head(&mut outer).await?;
        let code = parse_status_code(&status_line).unwrap_or(0);
        if code != 101 {
            return Err(format!("Expected 101 Switching Protocols, got {status_line}"));
        }
        let upgrade_hdr = resp_headers
            .iter()
            .find(|(k, _)| k == "upgrade")
            .map(|(_, v)| v.as_str());
        let actual_mode = resp_headers
            .iter()
            .find(|(k, _)| k == "x-kiro-cloud-mode")
            .map(|(_, v)| v.as_str());

        if upgrade_hdr.map(|v| v.eq_ignore_ascii_case(protocol)) != Some(true)
            || (direct && actual_mode != Some(DIRECT_MODE))
            || (!direct && actual_mode.is_some())
        {
            return Err("Unexpected relay protocol".to_string());
        }

        let tunnel = PrefixedStream {
            prefix: leftover,
            pos: 0,
            inner: outer,
        };

        if direct {
            let key = info
                .key
                .ok_or_else(|| "Missing direct key".to_string())?;
            let channel = DirectChannel::new(tunnel, key)?;
            Ok::<BoxStream, String>(Box::new(channel))
        } else {
            let sni = ServerName::try_from(target_host.to_string())
                .map_err(|_| "Invalid Kiro TLS server name".to_string())?;
            let inner_tls = tokio::time::timeout(
                Duration::from_secs(INNER_TLS_TIMEOUT_SECS),
                tls_connector().connect(sni, tunnel),
            )
            .await
            .map_err(|_| "Inner TLS handshake timeout".to_string())?
            .map_err(|e| format!("Inner TLS handshake failed: {e}"))?;
            Ok::<BoxStream, String>(Box::new(inner_tls))
        }
    };

    tokio::time::timeout(Duration::from_secs(TUNNEL_TIMEOUT_SECS), handshake)
        .await
        .map_err(|_| unavailable_err(origin, "隧道握手超时"))?
        .map_err(|e| unavailable_err(origin, e))
}

/// 测试完整云端链路：先探测 `/v1/mode`，再完成隧道 Upgrade 与内层 TLS 或直连密钥协商后断开。
pub async fn test_cloud_connection(origin: &str) -> CloudTestResult {
    let Some(norm) = normalize_cloud_origin(origin) else {
        return CloudTestResult {
            ok: false,
            origin: origin.to_string(),
            mode: None,
            latency_ms: None,
            error: Some("无效的 HTTPS 云端地址".to_string()),
            public_key: None,
        };
    };

    let info = match fetch_mode(&norm).await {
        Ok(i) => {
            if let Ok(mut g) = info_cache().lock() {
                g.insert(
                    norm.clone(),
                    CachedInfo {
                        info: i.clone(),
                        at_ms: now_ms(),
                    },
                );
            }
            i
        }
        Err(e) => {
            return CloudTestResult {
                ok: false,
                origin: norm,
                mode: None,
                latency_ms: None,
                error: Some(e),
                public_key: None,
            };
        }
    };

    let start = Instant::now();
    match open_cloud_stream(&norm, "management.us-east-1.kiro.dev", "test", &info).await {
        Ok(mut stream) => {
            if info.mode == "direct" {
                if let Err(e) = stream.flush().await {
                    return CloudTestResult {
                        ok: false,
                        origin: norm,
                        mode: Some(info.mode),
                        latency_ms: None,
                        error: Some(format!("直连密钥发送失败: {e}")),
                        public_key: info.public_key,
                    };
                }
            }
            let _ = stream.shutdown().await;
            clear_down(&norm);
            CloudTestResult {
                ok: true,
                origin: norm,
                mode: Some(info.mode),
                latency_ms: Some(start.elapsed().as_millis() as i64),
                error: None,
                public_key: info.public_key,
            }
        }
        Err(e) => CloudTestResult {
            ok: false,
            origin: norm,
            mode: Some(info.mode),
            latency_ms: None,
            error: Some(e.to_string()),
            public_key: info.public_key,
        },
    }
}

fn infer_operation(url: &Url, explicit: Option<&str>) -> &'static str {
    if let Some(op) = explicit {
        return match op {
            "login" => "login",
            "import" => "import",
            "chat" => "chat",
            _ => "models",
        };
    }
    if import_operation().is_some() {
        return "import";
    }
    let host = url.host_str().unwrap_or("");
    if host == "app.kiro.dev"
        || host == "prod.us-east-1.auth.desktop.kiro.dev"
        || host.starts_with("oidc.")
    {
        return "login";
    }
    let path = url.path().to_ascii_lowercase();
    if path.contains("generateassistantresponse")
        || path.contains("sendmessage")
        || path.contains("chat")
    {
        "chat"
    } else {
        "models"
    }
}

fn build_inner_request(
    target_url: &Url,
    method: &str,
    headers: &[(String, String)],
    body: Option<Vec<u8>>,
    direct_renewal_allowed: bool,
) -> Result<Request<Full<Bytes>>, String> {
    let m = Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
    let mut path_and_query = target_url.path().to_string();
    if path_and_query.is_empty() {
        path_and_query.push('/');
    }
    if let Some(q) = target_url.query() {
        path_and_query.push('?');
        path_and_query.push_str(q);
    }
    let uri: Uri = path_and_query.parse().map_err(|e| format!("{e}"))?;
    let host = target_url
        .host_str()
        .ok_or_else(|| "Missing target host".to_string())?;
    let host_val = match target_url.port() {
        Some(p) if p != 443 => format!("{host}:{p}"),
        _ => host.to_string(),
    };

    let effective_headers = if direct_renewal_allowed {
        direct_session_headers(headers)
    } else {
        headers.to_vec()
    };

    let mut builder = Request::builder().method(m).uri(uri);
    builder = builder.header(HOST, host_val);
    builder = builder.header(CONNECTION, "close");

    for (k, v) in effective_headers {
        if k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("connection") {
            continue;
        }
        let name = HeaderName::from_bytes(k.as_bytes()).map_err(|e| e.to_string())?;
        let val = HeaderValue::from_str(&v).map_err(|e| e.to_string())?;
        builder = builder.header(name, val);
    }

    let bytes = body.map(Bytes::from).unwrap_or_default();
    builder
        .body(Full::new(bytes))
        .map_err(|e| e.to_string())
}

async fn connect_with_failover(
    origin: &str,
    custom_modes: &HashMap<String, String>,
    target_host: &str,
    operation: &str,
) -> Result<(String, CloudInfo, BoxStream), String> {
    let candidates = cloud_candidates(origin);
    let mut last_err = CloudConnectionError(format!("云端节点不可用 ({origin})"));
    for candidate in candidates {
        let info = match resolve_cloud_info(&candidate, custom_modes).await {
            Ok(i) => i,
            Err(e) => {
                mark_down(&candidate);
                last_err = unavailable_err(&candidate, e);
                continue;
            }
        };
        match open_cloud_stream(&candidate, target_host, operation, &info).await {
            Ok(stream) => {
                clear_down(&candidate);
                return Ok((candidate, info, stream));
            }
            Err(e) => {
                mark_down(&candidate);
                last_err = e;
            }
        }
    }
    Err(last_err.to_string())
}

/// 经云端隧道发送普通 HTTP/1.1 请求并缓冲完整响应体。
#[allow(clippy::too_many_arguments)]
pub async fn perform_cloud_http(
    origin: &str,
    custom_modes: &HashMap<String, String>,
    target_url: &str,
    method: &str,
    headers: &[(String, String)],
    body: Option<Vec<u8>>,
    timeout_ms: u64,
    operation: Option<&str>,
) -> Result<HttpResponseData, String> {
    let parsed = Url::parse(target_url).map_err(|e| e.to_string())?;
    let target_host = parsed
        .host_str()
        .ok_or_else(|| "Missing target host".to_string())?
        .to_string();
    let op = infer_operation(&parsed, operation);

    let fut = async {
        // 仅在连接/握手阶段进行官方节点容灾；一旦开始发送内层请求绝不重放。
        let (_used_origin, info, stream) =
            connect_with_failover(origin, custom_modes, &target_host, op).await?;
        let direct_renewal_allowed = info.mode == "direct" && (op == "models" || op == "chat");

        let req = build_inner_request(&parsed, method, headers, body, direct_renewal_allowed)?;
        let io = TokioIo::new(stream);
        let (mut sender, conn) = http1::handshake(io)
            .await
            .map_err(|e| format!("Inner HTTP handshake failed: {e}"))?;
        tokio::spawn(async move {
            let _ = conn.await;
        });

        let res = sender
            .send_request(req)
            .await
            .map_err(|e| format!("Cloud request failed: {e}"))?;

        let status = res.status().as_u16();
        let ok = res.status().is_success();
        if direct_renewal_allowed {
            let renewed = res
                .headers()
                .get(DIRECT_RENEWED_HEADER)
                .and_then(|v| v.to_str().ok());
            accept_direct_renewal(renewed);
        }

        let mut hdr_map = HashMap::new();
        let mut set_cookies = Vec::new();
        for (k, v) in res.headers().iter() {
            let name = k.as_str().to_ascii_lowercase();
            if name == DIRECT_RENEWED_HEADER {
                continue;
            }
            let val = v.to_str().unwrap_or("").to_string();
            if name == "set-cookie" {
                set_cookies.push(val.clone());
            }
            hdr_map.insert(name, val);
        }

        let body_bytes = res
            .into_body()
            .collect()
            .await
            .map_err(|e| format!("Cloud response read failed: {e}"))?
            .to_bytes()
            .to_vec();

        Ok(HttpResponseData {
            ok,
            status,
            url: target_url.to_string(),
            headers: hdr_map,
            set_cookies,
            body: body_bytes,
        })
    };

    tokio::time::timeout(Duration::from_millis(timeout_ms), fut)
        .await
        .map_err(|_| "请求超时".to_string())?
}

fn incoming_to_reqwest_response(
    mut res: hyper::Response<hyper::body::Incoming>,
) -> reqwest::Response {
    res.headers_mut().remove(DIRECT_RENEWED_HEADER);
    let (parts, incoming) = res.into_parts();
    let stream = futures_util::stream::unfold(incoming, |mut body| async move {
        loop {
            match body.frame().await {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        if !data.is_empty() {
                            return Some((Ok::<Bytes, io::Error>(data), body));
                        }
                    }
                }
                Some(Err(e)) => {
                    return Some((Err(io::Error::new(io::ErrorKind::Other, e)), body));
                }
                None => return None,
            }
        }
    });
    let mut builder = hyper::Response::builder()
        .status(parts.status)
        .version(parts.version);
    if let Some(hdrs) = builder.headers_mut() {
        *hdrs = parts.headers;
    }
    let http_resp = builder
        .body(reqwest::Body::wrap_stream(stream))
        .expect("valid hyper-to-reqwest response");
    reqwest::Response::from(http_resp)
}

/// 经云端隧道发送流式 HTTP/1.1 请求。超时仅约束建连与首个响应头，读流阶段由 `cancel` 控制。
#[allow(clippy::too_many_arguments)]
pub async fn perform_cloud_http_stream(
    origin: &str,
    custom_modes: &HashMap<String, String>,
    target_url: &str,
    method: &str,
    headers: &[(String, String)],
    body: Option<Vec<u8>>,
    connect_timeout_ms: u64,
    cancel: Option<CancellationToken>,
    operation: Option<&str>,
) -> Result<reqwest::Response, String> {
    let parsed = Url::parse(target_url).map_err(|e| e.to_string())?;
    let target_host = parsed
        .host_str()
        .ok_or_else(|| "Missing target host".to_string())?
        .to_string();
    let op = infer_operation(&parsed, operation);

    let send_fut = async {
        // 仅在连接/握手阶段容灾切换。
        let (_used_origin, info, stream) =
            connect_with_failover(origin, custom_modes, &target_host, op).await?;
        let direct_renewal_allowed = info.mode == "direct" && (op == "models" || op == "chat");

        let req = build_inner_request(&parsed, method, headers, body, direct_renewal_allowed)?;
        let io = TokioIo::new(stream);
        let (mut sender, conn) = http1::handshake(io)
            .await
            .map_err(|e| format!("Inner HTTP handshake failed: {e}"))?;
        tokio::spawn(async move {
            let _ = conn.await;
        });

        let res = sender
            .send_request(req)
            .await
            .map_err(|e| format!("Cloud stream request failed: {e}"))?;

        if direct_renewal_allowed {
            let renewed = res
                .headers()
                .get(DIRECT_RENEWED_HEADER)
                .and_then(|v| v.to_str().ok());
            accept_direct_renewal(renewed);
        }

        Ok::<reqwest::Response, String>(incoming_to_reqwest_response(res))
    };

    let timeout_fut = tokio::time::sleep(Duration::from_millis(connect_timeout_ms));
    match cancel {
        Some(tok) => {
            tokio::select! {
                _ = tok.cancelled() => Err("已取消".to_string()),
                _ = timeout_fut => Err("连接超时".to_string()),
                r = send_fut => r,
            }
        }
        None => {
            tokio::select! {
                _ = timeout_fut => Err("连接超时".to_string()),
                r = send_fut => r,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_route_matches_upstream() {
        assert_eq!(cloud_route("app.kiro.dev").as_deref(), Some("portal"));
        assert_eq!(
            cloud_route("prod.us-east-1.auth.desktop.kiro.dev").as_deref(),
            Some("auth")
        );
        assert_eq!(
            cloud_route("oidc.us-east-1.amazonaws.com").as_deref(),
            Some("oidc/us-east-1")
        );
        assert_eq!(
            cloud_route("q.eu-central-1.amazonaws.com").as_deref(),
            Some("q/eu-central-1")
        );
        assert_eq!(
            cloud_route("codewhisperer.us-east-1.amazonaws.com").as_deref(),
            Some("codewhisperer/us-east-1")
        );
        assert_eq!(
            cloud_route("management.us-east-1.kiro.dev").as_deref(),
            Some("management/us-east-1")
        );
        assert_eq!(
            cloud_route("runtime.ap-southeast-1.kiro.dev").as_deref(),
            Some("runtime/ap-southeast-1")
        );
        assert_eq!(cloud_route("example.com"), None);
        assert_eq!(cloud_route("api.github.com"), None);
    }

    #[test]
    fn cloud_mode_and_active_mode() {
        assert_eq!(cloud_mode("https://kiro.life"), "relay");
        assert_eq!(cloud_mode("https://kiro.mom"), "direct");
        assert_eq!(cloud_mode("https://kiro.bar"), "direct");
        assert_eq!(cloud_mode("https://custom.example"), "custom");

        let mut modes = HashMap::new();
        assert_eq!(active_cloud_mode("https://custom.example", &modes), "relay");
        modes.insert("https://custom.example".to_string(), "direct".to_string());
        assert_eq!(active_cloud_mode("https://custom.example", &modes), "direct");
        assert_eq!(active_cloud_mode("https://kiro.life", &modes), "relay");
    }

    #[test]
    fn candidates_ring_order_and_custom_isolation() {
        assert_eq!(
            cloud_candidates("https://custom.example"),
            vec!["https://custom.example".to_string()]
        );
        let from_second = cloud_candidates("https://kiro.mom");
        assert_eq!(from_second.len(), 3);
        assert!(from_second.contains(&"https://kiro.life".to_string()));
        assert!(from_second.contains(&"https://kiro.mom".to_string()));
        assert!(from_second.contains(&"https://kiro.bar".to_string()));
    }
}
