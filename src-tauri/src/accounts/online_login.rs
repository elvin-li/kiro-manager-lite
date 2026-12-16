use crate::desktop::browser::open_url;
use crate::desktop::protocol::{register_kiro_protocol, unregister_kiro_protocol};
use crate::desktop::tray::focus_main_window;
use crate::kiro::endpoints::{oidc_endpoint, KIRO_AUTH_BASE, KIRO_OIDC_SCOPES, KIRO_START_URL};
use crate::logging::log;
use crate::net::{http_request, HttpResponseData};
use crate::types::{
    BuilderIdStartInfo, LoginPollResult, OnlineLoginCredentials, SocialCallbackPayload,
    DEFAULT_REGION,
};
use crate::utils::{now_ms, truncate_chars};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse};
use axum::routing::{any, get};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Emitter};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

const SOCIAL_REDIRECT_URI: &str = "kiro://kiro.kiroAgent/authenticate-success";
const PROTOCOL: &str = "kiro";
const LOGIN_TTL_MS: i64 = 10 * 60 * 1000;
const DEFAULT_EXPIRES_IN: i64 = 3600;
const SERVER_LINGER_MS: u64 = 2 * 60 * 1000;

static PROTOCOL_REGISTERED: AtomicBool = AtomicBool::new(false);
static NEXT_SERVER_ID: AtomicU64 = AtomicU64::new(1);
static APP_HANDLE: OnceLock<Mutex<Option<AppHandle>>> = OnceLock::new();
static SESSION: OnceLock<Mutex<Option<LoginSession>>> = OnceLock::new();
static LINGERING_SERVERS: OnceLock<Mutex<HashMap<u64, CancellationToken>>> = OnceLock::new();

fn app_lock() -> &'static Mutex<Option<AppHandle>> {
    APP_HANDLE.get_or_init(|| Mutex::new(None))
}

fn session_lock() -> &'static Mutex<Option<LoginSession>> {
    SESSION.get_or_init(|| Mutex::new(None))
}

fn lingering_lock() -> &'static Mutex<HashMap<u64, CancellationToken>> {
    LINGERING_SERVERS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn register_login_app(app: AppHandle) {
    *app_lock().lock().unwrap() = Some(app);
}

fn register_protocol() -> bool {
    unregister_kiro_protocol();
    let owned = register_kiro_protocol();
    PROTOCOL_REGISTERED.store(true, Ordering::SeqCst);
    log(
        "info",
        &format!("[Login] kiro:// protocol reclaimed (temporary), owned={owned}"),
    );
    owned
}

pub fn unregister_protocol() {
    if !PROTOCOL_REGISTERED.swap(false, Ordering::SeqCst) {
        return;
    }
    unregister_kiro_protocol();
    log("info", "[Login] kiro:// protocol unregistered");
}

pub fn handle_protocol_url(url: &str, app: &AppHandle) {
    if !url.starts_with(&format!("{PROTOCOL}://")) {
        return;
    }
    match Url::parse(url) {
        Ok(parsed) => {
            let mut code = None;
            let mut state = None;
            let mut error = None;
            for (k, v) in parsed.query_pairs() {
                match k.as_ref() {
                    "code" => code = Some(v.into_owned()),
                    "state" => state = Some(v.into_owned()),
                    "error" => error = Some(v.into_owned()),
                    _ => {}
                }
            }
            if code.is_none() && error.is_none() {
                return;
            }
            let _ = app.emit(
                "login:social-callback",
                SocialCallbackPayload { code, state, error },
            );
            focus_main_window(app);
        }
        Err(e) => {
            log("warn", &format!("[Login] failed to parse protocol url: {e}"));
        }
    }
}

#[derive(Clone)]
struct BuilderIdSession {
    client_id: String,
    client_secret: String,
    device_code: String,
    region: String,
    expires_at: i64,
}

#[derive(Clone)]
struct SocialSession {
    provider: String,
    code_verifier: String,
    state: String,
    expires_at: i64,
}

#[derive(Clone)]
struct EnterpriseResult {
    success: bool,
    credentials: Option<OnlineLoginCredentials>,
    error: Option<String>,
}

#[derive(Clone)]
struct EnterpriseSession {
    server_id: u64,
    shutdown: CancellationToken,
    expires_at: i64,
    result: Arc<Mutex<Option<EnterpriseResult>>>,
}

#[derive(Clone)]
enum LoginSession {
    BuilderId(BuilderIdSession),
    Social(SocialSession),
    Enterprise(EnterpriseSession),
}

impl LoginSession {
    fn expires_at(&self) -> i64 {
        match self {
            Self::BuilderId(s) => s.expires_at,
            Self::Social(s) => s.expires_at,
            Self::Enterprise(s) => s.expires_at,
        }
    }
}

fn linger_server(server_id: u64, shutdown: CancellationToken) {
    let mut g = lingering_lock().lock().unwrap();
    if g.contains_key(&server_id) {
        return;
    }
    g.insert(server_id, shutdown.clone());
    drop(g);

    tokio::spawn(async move {
        tokio::select! {
            _ = shutdown.cancelled() => {}
            _ = tokio::time::sleep(std::time::Duration::from_millis(SERVER_LINGER_MS)) => {
                shutdown.cancel();
            }
        }
        lingering_lock().lock().unwrap().remove(&server_id);
    });
}

pub fn shutdown_login_servers() {
    let tokens: Vec<CancellationToken> = {
        let mut g = lingering_lock().lock().unwrap();
        g.drain().map(|(_, tok)| tok).collect()
    };
    for tok in tokens {
        tok.cancel();
    }
    let current = session_lock().lock().unwrap().take();
    if let Some(LoginSession::Enterprise(ent)) = current {
        ent.shutdown.cancel();
    }
}

pub fn cancel_login() {
    let current = session_lock().lock().unwrap().take();
    match current {
        Some(LoginSession::Enterprise(ent)) => {
            linger_server(ent.server_id, ent.shutdown);
        }
        Some(LoginSession::Social(_)) => {
            unregister_protocol();
        }
        _ => {}
    }
}

fn is_expired(s: &LoginSession) -> bool {
    now_ms() > s.expires_at()
}

async fn post_json(url: &str, body: &serde_json::Value) -> Result<HttpResponseData, String> {
    let bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
    http_request(
        url,
        "POST",
        &[("Content-Type", "application/json")],
        Some(bytes),
        None,
    )
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterClientResp {
    client_id: String,
    client_secret: String,
}

async fn register_oidc_client(
    region: &str,
    grant_types: &[&str],
    issuer_url: &str,
    redirect_uris: Option<&[String]>,
) -> Result<(String, String), String> {
    let mut body = serde_json::json!({
        "clientName": "Kiro Manager Lite",
        "clientType": "public",
        "scopes": KIRO_OIDC_SCOPES,
        "grantTypes": grant_types,
        "issuerUrl": issuer_url,
    });
    if let Some(uris) = redirect_uris {
        body.as_object_mut().unwrap().insert(
            "redirectUris".to_string(),
            serde_json::Value::Array(uris.iter().cloned().map(serde_json::Value::String).collect()),
        );
    }

    let url = format!("{}/client/register", oidc_endpoint(region));
    let res = post_json(&url, &body).await?;
    if !res.ok {
        let text = res.text();
        if text.contains("UnauthorizedException") || text.contains("access denied") {
            return Err("授权失败：该组织可能未开通 Amazon Q Developer 权限，请联系 IAM Identity Center 管理员".to_string());
        }
        if text.to_lowercase().contains("invalid_request") {
            if issuer_url != KIRO_START_URL {
                return Err(format!(
                    "在 {region} 没有找到该 Start URL 对应的 IAM Identity Center 实例。IdC 实例只存在于创建时选定的那一个区域，请改用目录所在区域后重试（该区域与之后使用哪个区域的 Kiro 服务无关）。"
                ));
            }
            return Err(format!(
                "注册 OIDC 客户端失败：{region} 拒绝了该请求，请确认所选区域是否正确。"
            ));
        }
        return Err(format!("注册 OIDC 客户端失败：{}", truncate_chars(&text, 200)));
    }
    let parsed: RegisterClientResp = res.json()?;
    Ok((parsed.client_id, parsed.client_secret))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeviceAuthResp {
    device_code: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    interval: Option<u64>,
    expires_in: Option<u64>,
}

pub async fn start_builder_id_login(
    app: &AppHandle,
    region: Option<&str>,
    private_mode: Option<bool>,
) -> Result<BuilderIdStartInfo, String> {
    cancel_login();
    let reg = region
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_REGION)
        .to_string();

    let (client_id, client_secret) = register_oidc_client(
        &reg,
        &["urn:ietf:params:oauth:grant-type:device_code", "refresh_token"],
        KIRO_START_URL,
        None,
    )
    .await?;

    let dev_url = format!("{}/device_authorization", oidc_endpoint(&reg));
    let res = post_json(
        &dev_url,
        &serde_json::json!({
            "clientId": client_id,
            "clientSecret": client_secret,
            "startUrl": KIRO_START_URL,
        }),
    )
    .await?;
    if !res.ok {
        return Err(format!(
            "设备授权失败：{}",
            truncate_chars(&res.text(), 200)
        ));
    }

    let data: DeviceAuthResp = res.json()?;
    let interval = data.interval.unwrap_or(5);
    let expires_in = data.expires_in.unwrap_or(600);

    *session_lock().lock().unwrap() = Some(LoginSession::BuilderId(BuilderIdSession {
        client_id,
        client_secret,
        device_code: data.device_code,
        region: reg,
        expires_at: now_ms() + (expires_in as i64) * 1000,
    }));

    let verification_uri = data
        .verification_uri_complete
        .filter(|s| !s.is_empty())
        .unwrap_or(data.verification_uri);
    let opened = open_url(app, &verification_uri, private_mode).await?;

    Ok(BuilderIdStartInfo {
        private_mode: opened.private_mode,
        browser: opened.browser,
        user_code: data.user_code,
        verification_uri,
        interval,
        expires_in,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OidcTokenResp {
    access_token: String,
    refresh_token: String,
    expires_in: Option<i64>,
}

#[derive(Deserialize)]
struct OidcErrorResp {
    error: Option<String>,
}

pub async fn poll_builder_id_login() -> Result<LoginPollResult, String> {
    let bid = {
        let g = session_lock().lock().unwrap();
        match g.as_ref() {
            Some(LoginSession::BuilderId(s)) => {
                if is_expired(g.as_ref().unwrap()) {
                    drop(g);
                    cancel_login();
                    return Err("授权已超时，请重新开始".to_string());
                }
                s.clone()
            }
            _ => return Err("没有进行中的 Builder ID 登录".to_string()),
        }
    };

    let url = format!("{}/token", oidc_endpoint(&bid.region));
    let res = post_json(
        &url,
        &serde_json::json!({
            "clientId": bid.client_id,
            "clientSecret": bid.client_secret,
            "grantType": "urn:ietf:params:oauth:grant-type:device_code",
            "deviceCode": bid.device_code,
        }),
    )
    .await?;

    if res.status == 200 {
        let data: OidcTokenResp = res.json()?;
        cancel_login();
        return Ok(LoginPollResult {
            completed: true,
            credentials: Some(OnlineLoginCredentials {
                access_token: data.access_token,
                refresh_token: data.refresh_token,
                client_id: Some(bid.client_id),
                client_secret: Some(bid.client_secret),
                region: bid.region,
                start_url: None,
                expires_in: data.expires_in.unwrap_or(DEFAULT_EXPIRES_IN),
                auth_method: "IdC".to_string(),
                provider: "BuilderId".to_string(),
                profile_arn: None,
            }),
            slow_down: None,
        });
    }

    if res.status == 400 {
        let err_resp: OidcErrorResp = res.json().unwrap_or(OidcErrorResp { error: None });
        let err_code = err_resp.error.as_deref().unwrap_or("");
        if err_code == "authorization_pending" {
            return Ok(LoginPollResult {
                completed: false,
                credentials: None,
                slow_down: None,
            });
        }
        if err_code == "slow_down" {
            return Ok(LoginPollResult {
                completed: false,
                credentials: None,
                slow_down: Some(true),
            });
        }
        cancel_login();
        if err_code == "expired_token" {
            return Err("设备码已过期，请重新开始".to_string());
        }
        if err_code == "access_denied" {
            return Err("用户拒绝了授权".to_string());
        }
        return Err(format!("授权失败：{err_code}"));
    }

    Err(format!("未预期的响应状态：{}", res.status))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SocialLoginStartInfo {
    pub login_url: String,
    pub private_mode: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser: Option<String>,
}

pub async fn start_social_login(
    app: &AppHandle,
    provider: &str,
    private_mode: Option<bool>,
) -> Result<SocialLoginStartInfo, String> {
    if provider != "Google" && provider != "Github" {
        return Err(format!("不支持的社交登录方式：{provider}"));
    }
    cancel_login();

    let mut verifier_bytes = [0u8; 64];
    rand::thread_rng().fill_bytes(&mut verifier_bytes);
    let code_verifier: String = URL_SAFE_NO_PAD
        .encode(verifier_bytes)
        .chars()
        .take(128)
        .collect();

    let mut hasher = Sha256::new();
    hasher.update(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(hasher.finalize());

    let mut state_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut state_bytes);
    let state = URL_SAFE_NO_PAD.encode(state_bytes);

    let mut login_url =
        Url::parse(&format!("{KIRO_AUTH_BASE}/login")).map_err(|e| e.to_string())?;
    login_url
        .query_pairs_mut()
        .append_pair("idp", provider)
        .append_pair("redirect_uri", SOCIAL_REDIRECT_URI)
        .append_pair("code_challenge", &code_challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state);

    *session_lock().lock().unwrap() = Some(LoginSession::Social(SocialSession {
        provider: provider.to_string(),
        code_verifier,
        state,
        expires_at: now_ms() + LOGIN_TTL_MS,
    }));

    if !register_protocol() {
        cancel_login();
        return Err(
            "无法接管 kiro:// 回调协议，社交登录的回调会被其它应用接走。这通常发生在开发模式下（未声明该协议）；请使用正式安装的版本，或改用 Builder ID / 企业版登录。".to_string(),
        );
    }

    let url_str = login_url.to_string();
    let opened = open_url(app, &url_str, private_mode).await?;
    Ok(SocialLoginStartInfo {
        login_url: url_str,
        private_mode: opened.private_mode,
        browser: opened.browser,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SocialTokenResp {
    access_token: String,
    refresh_token: String,
    profile_arn: Option<String>,
    expires_in: Option<i64>,
}

pub async fn complete_social_login(
    code: &str,
    state: &str,
) -> Result<OnlineLoginCredentials, String> {
    let social = {
        let g = session_lock().lock().unwrap();
        match g.as_ref() {
            Some(LoginSession::Social(s)) => s.clone(),
            _ => return Err("没有进行中的社交登录".to_string()),
        }
    };

    if state != social.state {
        cancel_login();
        return Err("state 参数不匹配，已中止登录".to_string());
    }

    let url = format!("{KIRO_AUTH_BASE}/oauth/token");
    let res = post_json(
        &url,
        &serde_json::json!({
            "code": code,
            "code_verifier": social.code_verifier,
            "redirect_uri": SOCIAL_REDIRECT_URI,
        }),
    )
    .await?;

    if !res.ok {
        let text = res.text();
        cancel_login();
        return Err(format!("Token 交换失败：{}", truncate_chars(&text, 200)));
    }

    let data: SocialTokenResp = res.json()?;
    cancel_login();

    Ok(OnlineLoginCredentials {
        access_token: data.access_token,
        refresh_token: data.refresh_token,
        client_id: None,
        client_secret: None,
        region: DEFAULT_REGION.to_string(),
        start_url: None,
        expires_in: data.expires_in.unwrap_or(DEFAULT_EXPIRES_IN),
        auth_method: "social".to_string(),
        provider: social.provider,
        profile_arn: data.profile_arn,
    })
}

// ============ Enterprise：IAM Identity Center 授权码 + PKCE ============

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn callback_page(title: &str, detail: &str, ok: bool) -> String {
    let t = html_escape(title);
    let d = html_escape(detail);
    let color = if ok { "#16a34a" } else { "#dc2626" };
    let icon = if ok {
        r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" width="72" height="72"><path d="M22 11.08V12a10 10 0 1 1-5.93-9.14"/><polyline points="22 4 12 14.01 9 11.01"/></svg>"#
    } else {
        r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" width="72" height="72"><circle cx="12" cy="12" r="10"/><line x1="15" y1="9" x2="9" y2="15"/><line x1="9" y1="9" x2="15" y2="15"/></svg>"#
    };
    format!(
        r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{t} · Kiro Manager Lite</title>
<style>
  * {{ box-sizing: border-box; }}
  html, body {{ height: 100%; margin: 0; }}
  body {{
    font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', 'PingFang SC', 'Microsoft YaHei', sans-serif;
    display: flex; align-items: center; justify-content: center;
    min-height: 100vh; background: #f5f6fa; color: #1f2329;
  }}
  .card {{
    display: flex; flex-direction: column; align-items: center;
    text-align: center; padding: 48px 40px; max-width: 440px;
  }}
  .icon {{ color: {color}; margin-bottom: 20px; line-height: 0; }}
  h1 {{ font-size: 24px; margin: 0 0 10px; font-weight: 600; }}
  p {{ margin: 0 0 28px; color: #6b7280; font-size: 15px; line-height: 1.6; }}
  button {{
    border: none; border-radius: 8px; padding: 10px 22px;
    background: #7c3aed; color: #fff; font-size: 14px; cursor: pointer;
    transition: opacity .15s ease;
  }}
  button:hover {{ opacity: .88; }}
  button:disabled {{ opacity: .6; cursor: default; }}
  .hint {{ margin-top: 14px; font-size: 13px; color: #9ca3af; display: none; }}
  .brand {{ margin-top: 32px; font-size: 13px; color: #9ca3af; letter-spacing: .3px; }}
  @media (prefers-color-scheme: dark) {{
    body {{ background: #101216; color: rgba(255,255,255,.9); }}
    p {{ color: rgba(255,255,255,.55); }}
    .hint, .brand {{ color: rgba(255,255,255,.4); }}
  }}
</style>
</head>
<body>
  <div class="card">
    <div class="icon">{icon}</div>
    <h1>{t}</h1>
    <p>{d}</p>
    <button id="back" type="button">打开 Kiro Manager Lite</button>
    <div class="hint" id="hint">已唤起 Kiro Manager Lite，可以关闭此标签页了。</div>
    <div class="brand">Kiro Manager Lite</div>
  </div>
</body>
<script>
  var backBtn = document.getElementById('back')
  var hint = document.getElementById('hint')
  backBtn.addEventListener('click', function () {{
    backBtn.disabled = true
    fetch('/focus', {{ method: 'POST', cache: 'no-store' }})
      .catch(function () {{
        window.location.href = 'kml://focus'
      }})
      .then(function () {{
        hint.style.display = 'block'
        backBtn.disabled = false
      }})
  }})
</script>
</html>"#
    )
}

#[derive(Clone)]
struct CallbackServerState {
    server_id: u64,
    region: String,
    start_url: String,
    client_id: String,
    client_secret: String,
    redirect_uri: String,
    code_verifier: String,
    expected_state: String,
    result: Arc<Mutex<Option<EnterpriseResult>>>,
}

fn is_active_enterprise_server(server_id: u64) -> bool {
    let g = session_lock().lock().unwrap();
    matches!(g.as_ref(), Some(LoginSession::Enterprise(s)) if s.server_id == server_id)
}

async fn handle_focus() -> StatusCode {
    let app_opt = app_lock().lock().unwrap().clone();
    if let Some(app) = app_opt {
        focus_main_window(&app);
    }
    StatusCode::NO_CONTENT
}

async fn handle_fallback(State(st): State<CallbackServerState>) -> (StatusCode, &'static str) {
    if !is_active_enterprise_server(st.server_id) {
        (StatusCode::GONE, "Gone")
    } else {
        (StatusCode::NOT_FOUND, "Not Found")
    }
}

async fn handle_oauth_callback(
    State(st): State<CallbackServerState>,
    Query(params): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    if !is_active_enterprise_server(st.server_id) {
        return (StatusCode::GONE, Html("Gone".to_string())).into_response();
    }

    if let Some(error) = params.get("error").filter(|s| !s.is_empty()) {
        *st.result.lock().unwrap() = Some(EnterpriseResult {
            success: false,
            credentials: None,
            error: Some(format!("授权失败：{error}")),
        });
        return Html(callback_page(
            "授权失败",
            "可以关闭此页面，回到应用查看详情。",
            false,
        ))
        .into_response();
    }

    if params.get("state").map(String::as_str) != Some(st.expected_state.as_str()) {
        *st.result.lock().unwrap() = Some(EnterpriseResult {
            success: false,
            credentials: None,
            error: Some("state 参数不匹配，已中止登录".to_string()),
        });
        return Html(callback_page(
            "授权失败",
            "state 校验未通过，请回到应用重试。",
            false,
        ))
        .into_response();
    }

    let Some(code) = params.get("code").filter(|s| !s.is_empty()).cloned() else {
        *st.result.lock().unwrap() = Some(EnterpriseResult {
            success: false,
            credentials: None,
            error: Some("回调中没有授权码".to_string()),
        });
        return Html(callback_page(
            "授权失败",
            "未收到授权码，请回到应用重试。",
            false,
        ))
        .into_response();
    };

    tokio::spawn(async move {
        let token_url = format!("{}/token", oidc_endpoint(&st.region));
        let outcome = match post_json(
            &token_url,
            &serde_json::json!({
                "clientId": st.client_id,
                "clientSecret": st.client_secret,
                "grantType": "authorization_code",
                "redirectUri": st.redirect_uri,
                "code": code,
                "codeVerifier": st.code_verifier,
            }),
        )
        .await
        {
            Ok(res) => {
                if !res.ok {
                    EnterpriseResult {
                        success: false,
                        credentials: None,
                        error: Some(format!(
                            "获取 Token 失败：{}",
                            truncate_chars(&res.text(), 200)
                        )),
                    }
                } else {
                    match res.json::<OidcTokenResp>() {
                        Ok(data) => EnterpriseResult {
                            success: true,
                            credentials: Some(OnlineLoginCredentials {
                                access_token: data.access_token,
                                refresh_token: data.refresh_token,
                                client_id: Some(st.client_id),
                                client_secret: Some(st.client_secret),
                                region: st.region,
                                start_url: Some(st.start_url),
                                expires_in: data.expires_in.unwrap_or(DEFAULT_EXPIRES_IN),
                                auth_method: "IdC".to_string(),
                                provider: "Enterprise".to_string(),
                                profile_arn: None,
                            }),
                            error: None,
                        },
                        Err(e) => EnterpriseResult {
                            success: false,
                            credentials: None,
                            error: Some(e),
                        },
                    }
                }
            }
            Err(e) => EnterpriseResult {
                success: false,
                credentials: None,
                error: Some(if e.is_empty() {
                    "获取 Token 失败".to_string()
                } else {
                    e
                }),
            },
        };
        *st.result.lock().unwrap() = Some(outcome);
    });

    Html(callback_page(
        "授权成功",
        "正在获取令牌，可以关闭此页面并返回 Kiro Manager Lite。",
        true,
    ))
    .into_response()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnterpriseLoginStartInfo {
    pub authorize_url: String,
    pub expires_in: u64,
    pub private_mode: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser: Option<String>,
}

pub async fn start_enterprise_login(
    app: &AppHandle,
    start_url: &str,
    region: Option<&str>,
    private_mode: Option<bool>,
) -> Result<EnterpriseLoginStartInfo, String> {
    if app_lock().lock().unwrap().is_none() {
        register_login_app(app.clone());
    }
    if !start_url.to_lowercase().starts_with("https://") {
        return Err("SSO Start URL 必须以 https:// 开头".to_string());
    }
    cancel_login();

    let reg = region
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_REGION)
        .to_string();

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|_| "无法分配本地回调端口".to_string())?;
    let port = listener
        .local_addr()
        .map_err(|_| "无法分配本地回调端口".to_string())?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/oauth/callback");

    let (client_id, client_secret) = register_oidc_client(
        &reg,
        &["authorization_code", "refresh_token"],
        start_url,
        Some(std::slice::from_ref(&redirect_uri)),
    )
    .await?;

    let mut verifier_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut verifier_bytes);
    let code_verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);

    let mut hasher = Sha256::new();
    hasher.update(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(hasher.finalize());
    let state = Uuid::new_v4().to_string();

    let server_id = NEXT_SERVER_ID.fetch_add(1, Ordering::Relaxed);
    let shutdown = CancellationToken::new();
    let result = Arc::new(Mutex::new(None));

    let server_state = CallbackServerState {
        server_id,
        region: reg.clone(),
        start_url: start_url.to_string(),
        client_id: client_id.clone(),
        client_secret,
        redirect_uri: redirect_uri.clone(),
        code_verifier,
        expected_state: state.clone(),
        result: result.clone(),
    };

    let router = Router::new()
        .route("/focus", any(handle_focus))
        .route("/oauth/callback", get(handle_oauth_callback))
        .fallback(handle_fallback)
        .with_state(server_state);

    let shutdown_clone = shutdown.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                shutdown_clone.cancelled().await;
            })
            .await;
    });

    *session_lock().lock().unwrap() = Some(LoginSession::Enterprise(EnterpriseSession {
        server_id,
        shutdown,
        expires_at: now_ms() + LOGIN_TTL_MS,
        result,
    }));

    let mut auth_url =
        Url::parse(&format!("{}/authorize", oidc_endpoint(&reg))).map_err(|e| e.to_string())?;
    auth_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scopes", &KIRO_OIDC_SCOPES.join(","))
        .append_pair("state", &state)
        .append_pair("code_challenge", &code_challenge)
        .append_pair("code_challenge_method", "S256");

    let authorize_url = auth_url.to_string();
    let opened = open_url(app, &authorize_url, private_mode).await?;

    Ok(EnterpriseLoginStartInfo {
        authorize_url,
        expires_in: (LOGIN_TTL_MS / 1000) as u64,
        private_mode: opened.private_mode,
        browser: opened.browser,
    })
}

pub async fn poll_enterprise_login() -> Result<LoginPollResult, String> {
    let ent = {
        let g = session_lock().lock().unwrap();
        match g.as_ref() {
            Some(LoginSession::Enterprise(s)) => {
                if is_expired(g.as_ref().unwrap()) {
                    drop(g);
                    cancel_login();
                    return Err("授权已超时，请重新开始".to_string());
                }
                s.clone()
            }
            _ => return Err("没有进行中的 Enterprise SSO 登录".to_string()),
        }
    };

    let result_opt = ent.result.lock().unwrap().clone();
    let Some(res) = result_opt else {
        return Ok(LoginPollResult {
            completed: false,
            credentials: None,
            slow_down: None,
        });
    };

    cancel_login();
    if !res.success {
        return Err(res.error.unwrap_or_else(|| "授权失败".to_string()));
    }
    let creds = res.credentials.ok_or_else(|| "授权失败".to_string())?;
    Ok(LoginPollResult {
        completed: true,
        credentials: Some(creds),
        slow_down: None,
    })
}
