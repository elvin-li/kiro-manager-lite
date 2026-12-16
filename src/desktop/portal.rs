// 用指定账号的凭证打开 Kiro 官网后台（独立 --portal 子进程运行 WebKit，关窗即完全回收内存）
use crate::desktop::browser::is_http_url;
use crate::logging::log;
use crate::net::http_request;
use crate::net::outbound_log::record_outbound;
use crate::types::{accept_language_for, Account, DEFAULT_REGION};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock, RwLock};

const PORTAL_ORIGIN: &str = "https://app.kiro.dev";
const BAR_HEIGHT: f64 = 82.0;
const LOAD_TIMEOUT_MS: u64 = 6000;
const LOAD_ATTEMPTS: usize = 4;

const IP_LOOKUP_SITES: &[(&str, &str)] = &[
    ("ip.me", "https://ip.me/"),
    ("ip.nchu.edu.cn", "https://ip.nchu.edu.cn/"),
    ("ipip.net", "https://www.ipip.net/"),
];

static ACCEPT_LANGUAGE: OnceLock<RwLock<String>> = OnceLock::new();
static CHILD_PIDS: OnceLock<Mutex<Vec<Child>>> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortalCookieSpec {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortalLaunchRequest {
    pub url: String,
    pub title: String,
    pub user_agent: String,
    pub accept_language: String,
    #[serde(default)]
    pub cookies: Vec<PortalCookieSpec>,
    #[serde(default)]
    pub cookie_domain: Option<String>,
}

fn child_list() -> &'static Mutex<Vec<Child>> {
    CHILD_PIDS.get_or_init(|| Mutex::new(Vec::new()))
}

fn accept_language_store() -> &'static RwLock<String> {
    ACCEPT_LANGUAGE.get_or_init(|| RwLock::new(accept_language_for(None)))
}

fn platform_token() -> &'static str {
    if cfg!(target_os = "macos") {
        "Macintosh; Intel Mac OS X 10_15_7"
    } else if cfg!(target_os = "windows") {
        "Windows NT 10.0; Win64; x64"
    } else {
        "X11; Linux x86_64"
    }
}

/// 内置浏览器声明的 UA，同时供订阅 CSRF 接口复用保持同一会话指纹
pub fn in_app_chrome_user_agent() -> String {
    format!(
        "Mozilla/5.0 ({}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36",
        platform_token()
    )
}

/// 设置应用内网页的地区（Accept-Language）
pub fn set_in_app_locale(locale: Option<&str>) {
    let next = accept_language_for(locale);
    *accept_language_store().write().unwrap() = next;
}

pub fn current_accept_language() -> String {
    accept_language_store().read().unwrap().clone()
}

fn service_region(region: Option<&str>) -> &'static str {
    if region.unwrap_or("").starts_with("eu-") {
        "eu-central-1"
    } else {
        "us-east-1"
    }
}

async fn resolve_portal_arn(account: &Account) -> String {
    if let Some(arn) = account.profile_arn.as_deref().filter(|s| !s.is_empty()) {
        return arn.to_string();
    }
    if let Some(arn) = account
        .credentials
        .profile_arn
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        return arn.to_string();
    }
    if account.idp != "Enterprise" {
        return String::new();
    }
    let token = account.credentials.access_token.trim();
    if token.is_empty() {
        return String::new();
    }
    let region = account
        .credentials
        .region
        .as_deref()
        .unwrap_or(DEFAULT_REGION);
    let endpoint = format!(
        "https://codewhisperer.{}.amazonaws.com/ListAvailableProfiles",
        service_region(Some(region))
    );
    let auth = format!("Bearer {token}");
    let inv_id = uuid::Uuid::new_v4().to_string();
    let headers = [
        ("Content-Type", "application/json"),
        ("Authorization", auth.as_str()),
        ("amz-sdk-invocation-id", inv_id.as_str()),
        ("amz-sdk-request", "attempt=1; max=1"),
    ];
    match http_request(&endpoint, "POST", &headers, Some(b"{}".to_vec()), Some(15_000)).await {
        Ok(res) if res.ok => {
            if let Ok(val) = res.json::<Value>() {
                if let Some(arn) = val
                    .get("profiles")
                    .and_then(|p| p.as_array())
                    .and_then(|arr| arr.first())
                    .and_then(|item| item.get("arn"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    log("info", "[KiroPortal] Enterprise 账号缺 profileArn，已现查补齐");
                    return arn.to_string();
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

fn spawn_portal_child(req: &PortalLaunchRequest) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("无法获取可执行文件路径：{e}"))?;
    let payload = serde_json::to_vec(req).map_err(|e| e.to_string())?;

    let mut child = Command::new(exe)
        .arg("--portal")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("无法启动内置浏览器子进程：{e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&payload);
        let _ = stdin.flush();
    }

    let mut list = child_list().lock().unwrap();
    // 顺便回收已经退出的旧子进程句柄
    list.retain_mut(|c| !matches!(c.try_wait(), Ok(Some(_))));
    list.push(child);
    Ok(())
}

/// 以指定账号的凭证打开 Kiro 官网后台（独立 --portal 隔离进程）
pub async fn open_account_portal(account: Account) -> Result<Value, String> {
    let access_token = account.credentials.access_token.trim().to_string();
    let refresh_token = account.credentials.refresh_token.trim().to_string();
    if access_token.is_empty() && refresh_token.is_empty() {
        return Err("账号缺少凭证，无法登录官网".to_string());
    }

    let profile_arn = resolve_portal_arn(&account).await;
    let title = format!("Kiro 官网 - {}", account.email);
    let mut cookies = Vec::new();
    if !account.idp.is_empty() {
        cookies.push(PortalCookieSpec {
            name: "Idp".to_string(),
            value: account.idp.clone(),
        });
    }
    if !access_token.is_empty() {
        cookies.push(PortalCookieSpec {
            name: "AccessToken".to_string(),
            value: access_token,
        });
    }
    if !refresh_token.is_empty() {
        cookies.push(PortalCookieSpec {
            name: "RefreshToken".to_string(),
            value: refresh_token,
        });
    }
    if !profile_arn.is_empty() {
        cookies.push(PortalCookieSpec {
            name: "ProfileArn".to_string(),
            value: profile_arn,
        });
    }

    let req = PortalLaunchRequest {
        url: PORTAL_ORIGIN.to_string(),
        title,
        user_agent: in_app_chrome_user_agent(),
        accept_language: current_accept_language(),
        cookies,
        cookie_domain: Some("app.kiro.dev".to_string()),
    };

    spawn_portal_child(&req)?;
    log(
        "info",
        &format!("[KiroPortal] 已拉起独立官网窗口子进程：{}", account.email),
    );
    Ok(json!({ "url": PORTAL_ORIGIN }))
}

/// 用独立内置浏览器进程打开任意 http(s) 链接（Stripe 账单 / 结算页等）
pub async fn open_in_app_url(url: &str, title: Option<&str>) -> Result<Value, String> {
    let trimmed = url.trim();
    if !is_http_url(trimmed) {
        return Err("只支持 http(s) 链接".to_string());
    }
    let req = PortalLaunchRequest {
        url: trimmed.to_string(),
        title: title.filter(|s| !s.is_empty()).unwrap_or("Kiro").to_string(),
        user_agent: in_app_chrome_user_agent(),
        accept_language: current_accept_language(),
        cookies: Vec::new(),
        cookie_domain: None,
    };
    spawn_portal_child(&req)?;
    Ok(json!({ "url": trimmed }))
}

/// 关闭全部内置浏览器子进程（应用退出时调用）
pub fn close_portal_windows() {
    let mut list = child_list().lock().unwrap();
    for mut child in list.drain(..) {
        let _ = child.kill();
        let _ = child.wait();
    }
}

// ============ --portal 隔离进程实现（tao + wry，窗口关闭即进程退出，主进程零 WebKit 常驻） ============

#[derive(Debug, Clone)]
enum PortalEvent {
    BarAction { name: String, payload: Option<String> },
    BarReady,
    PageLoadStarted(String),
    PageLoadFinished(String),
    TitleChanged(String),
    WatchdogCheck { round: u64, attempt: usize, start_gen: u64, target: String },
    OpenExternal(String),
    MenuCommand(String),
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PortalBarState {
    url: String,
    title: String,
    can_go_back: bool,
    can_go_forward: bool,
    loading: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

struct PortalShellState {
    url: String,
    title: String,
    loading: bool,
    failed_url: Option<String>,
    note: Option<String>,
    round: u64,
    load_gen: u64,
    history: Vec<String>,
    history_index: Option<usize>,
}

impl PortalShellState {
    fn bar_state(&self) -> PortalBarState {
        let idx = self.history_index.unwrap_or(0);
        PortalBarState {
            url: self.url.clone(),
            title: self.title.clone(),
            can_go_back: !self.history.is_empty() && idx > 0,
            can_go_forward: !self.history.is_empty() && idx + 1 < self.history.len(),
            loading: self.loading,
            note: self.note.clone(),
        }
    }

    fn record_visit(&mut self, url: &str) {
        if url.is_empty() || url.starts_with("data:") || url == "about:blank" {
            return;
        }
        if let Some(idx) = self.history_index {
            if self.history.get(idx).map(String::as_str) == Some(url) {
                return;
            }
            if idx > 0 && self.history.get(idx - 1).map(String::as_str) == Some(url) {
                self.history_index = Some(idx - 1);
                return;
            }
            if self.history.get(idx + 1).map(String::as_str) == Some(url) {
                self.history_index = Some(idx + 1);
                return;
            }
            self.history.truncate(idx + 1);
        }
        self.history.push(url.to_string());
        self.history_index = Some(self.history.len() - 1);
    }
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn url_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

fn error_html(url: &str, code: i32, desc: &str) -> String {
    let safe_url = escape_html(url);
    let reason = escape_html(if desc.is_empty() { "未知错误" } else { desc });
    let code_text = if code != 0 {
        format!(" · 错误代码 {code}")
    } else {
        String::new()
    };
    let retry_url_json = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"<!doctype html>
<html lang="zh-CN">
<head><meta charset="utf-8" />
<style>
  * {{ margin: 0; padding: 0; box-sizing: border-box; }}
  body {{
    height: 100vh; display: flex; flex-direction: column;
    align-items: center; justify-content: center; gap: 10px; padding: 24px;
    font: 14px -apple-system, 'Segoe UI', 'PingFang SC', 'Microsoft YaHei', sans-serif;
    color: #1f2328; background: #fff; text-align: center;
  }}
  h1 {{ font-size: 17px; font-weight: 600; }}
  p {{ color: #6b7075; font-size: 13px; max-width: 520px; word-break: break-all; }}
  code {{
    font-family: 'SF Mono', Menlo, Consolas, monospace; font-size: 12px;
    background: #f3f4f6; padding: 2px 6px; border-radius: 5px;
  }}
  button {{
    margin-top: 6px; padding: 7px 18px; font-size: 13px;
    border: 0; border-radius: 7px; background: #6c5ce7; color: #fff; cursor: pointer;
  }}
  button:hover {{ background: #5b4bd6; }}
</style></head>
<body>
  <h1>页面打不开</h1>
  <p>{reason}{code_text}</p>
  <p><code>{safe_url}</code></p>
  <button id="retry">重试</button>
<script>
  document.getElementById('retry').addEventListener('click', function () {{
    location.href = {retry_url_json};
  }});
</script>
</body></html>"#
    )
}

fn to_navigable_url(input: &str) -> String {
    let text = input.trim();
    if text.is_empty() {
        return String::new();
    }
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return text.to_string();
    }
    for blocked in [
        "about:",
        "chrome:",
        "devtools:",
        "file:",
        "javascript:",
        "data:",
        "blob:",
        "view-source:",
    ] {
        if lower.starts_with(blocked) {
            return String::new();
        }
    }
    static DOMAIN_RE: OnceLock<Regex> = OnceLock::new();
    static HOST_PORT_RE: OnceLock<Regex> = OnceLock::new();
    let domain_re = DOMAIN_RE.get_or_init(|| Regex::new(r"^[^\s]+\.[^\s]+$").unwrap());
    let host_port_re =
        HOST_PORT_RE.get_or_init(|| Regex::new(r"^[^\s:]+:\d+(/[^\s]*)?$").unwrap());
    if domain_re.is_match(text) || host_port_re.is_match(text) {
        return format!("https://{text}");
    }
    format!(
        "https://www.baidu.com/s?wd={}",
        url_encode_component(text)
    )
}

fn opener_sensitive_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(accounts\.google\.|appleid\.apple\.com|github\.com/(login|sessions)|amazoncognito\.com|oauth|openid|/signin|/sso|saml)",
        )
        .unwrap()
    })
}

fn portal_bar_html() -> &'static str {
    r#"<!doctype html>
<html lang="zh-CN">
<head><meta charset="utf-8" />
<style>
  * { margin: 0; padding: 0; box-sizing: border-box; }
  html, body { height: 100%; overflow: hidden; }
  body {
    display: flex; flex-direction: column;
    font: 13px -apple-system, 'Segoe UI', 'PingFang SC', 'Microsoft YaHei', sans-serif;
    color: #1f2328; background: #f6f7f9; border-bottom: 1px solid #e3e5e8;
    -webkit-user-select: none; user-select: none;
  }
  #row1 { flex: 0 0 44px; display: flex; align-items: center; padding: 0 12px; }
  #row2 { flex: 0 0 38px; display: flex; align-items: center; gap: 6px; padding: 0 8px 6px; }
  #nav { flex: 0 0 auto; display: flex; align-items: center; gap: 4px; }
  #nav button { height: 28px; border: 1px solid #dcdfe3; background: #fff; }
  #nav button:hover:not(:disabled) { background: #eef0f3; }
  #nav button:disabled { background: #fafbfc; border-color: #e6e8eb; }
  #url {
    flex: 1; min-width: 0; height: 28px; padding: 0 10px; font: inherit;
    color: #1f2328; border: 1px solid #dcdfe3; border-radius: 7px; background: #fff; outline: none;
  }
  #url:focus { border-color: #6c5ce7; }
  #go { flex: 0 0 auto; width: auto; height: 28px; padding: 0 12px; border-radius: 7px; background: #6c5ce7; color: #fff; font: inherit; }
  #go:hover { background: #5b4bd6; }
  #more {
    width: auto; height: 28px; padding: 0 8px 0 10px; display: flex; align-items: center; gap: 4px;
    border: 1px solid #dcdfe3; background: #fff; font: inherit; color: #3c4043;
  }
  button {
    flex: 0 0 auto; width: 28px; height: 28px; display: grid; place-items: center;
    border: 0; border-radius: 7px; background: transparent; color: #3c4043; cursor: pointer;
  }
  button:hover:not(:disabled) { background: rgba(0,0,0,0.07); }
  button:disabled { color: #c2c5c9; cursor: default; }
  svg { width: 16px; height: 16px; fill: none; stroke: currentColor; stroke-width: 2; stroke-linecap: round; stroke-linejoin: round; }
  #title { flex: 1; min-width: 0; margin: 0 6px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; text-align: center; color: #3c4043; }
  #title.loading { color: #8b8f94; }
  #progress { position: fixed; left: 0; bottom: 0; height: 2px; width: 100%; overflow: hidden; opacity: 0; transition: opacity 0.2s; }
  #progress.on { opacity: 1; }
  #progress::after { content: ''; position: absolute; inset: 0; width: 40%; background: linear-gradient(90deg, transparent, #6c5ce7, transparent); animation: slide 1.1s linear infinite; }
  @keyframes slide { from { transform: translateX(-100%); } to { transform: translateX(350%); } }
</style>
</head>
<body>
  <div id="row1"><div id="title"></div></div>
  <div id="row2">
    <div id="nav">
      <button id="back" title="后退">
        <svg viewBox="0 0 24 24"><path d="M15 19l-7-7 7-7" /></svg>
      </button>
      <button id="forward" title="前进">
        <svg viewBox="0 0 24 24"><path d="M9 5l7 7-7 7" /></svg>
      </button>
      <button id="reload" title="刷新">
        <svg viewBox="0 0 24 24"><path d="M20 11a8 8 0 1 0-2.3 5.7" /><path d="M20 5v6h-6" /></svg>
      </button>
    </div>
    <input id="url" type="text" spellcheck="false" autocomplete="off" placeholder="输入网址后回车跳转，非网址按百度搜索" />
    <button id="go" title="跳转">跳转</button>
    <button id="more" title="更多操作">更多 ▾</button>
  </div>
  <div id="progress"></div>
<script>
  const send = (action, payload) => {
    window.ipc.postMessage(JSON.stringify({ type: 'action', action, payload: payload ?? null }));
  };
  const backBtn = document.getElementById('back');
  const fwdBtn = document.getElementById('forward');
  const relBtn = document.getElementById('reload');
  const urlInput = document.getElementById('url');
  const goBtn = document.getElementById('go');
  const moreBtn = document.getElementById('more');
  const titleEl = document.getElementById('title');
  const progressEl = document.getElementById('progress');

  backBtn.onclick = () => send('back');
  fwdBtn.onclick = () => send('forward');
  relBtn.onclick = () => send(relBtn.dataset.loading === '1' ? 'stop' : 'reload');
  goBtn.onclick = () => send('navigate', urlInput.value);
  urlInput.addEventListener('keydown', (e) => { if (e.key === 'Enter') send('navigate', urlInput.value); });
  moreBtn.onclick = () => {
    const r = moreBtn.getBoundingClientRect();
    send('menu', JSON.stringify({ x: r.left, y: r.bottom + 4 }));
  };

  window.__PORTAL_SET_STATE__ = (s) => {
    if (document.activeElement !== urlInput && typeof s.url === 'string') {
      urlInput.value = s.url;
    }
    titleEl.textContent = s.note || s.title || '';
    titleEl.className = s.loading ? 'loading' : '';
    backBtn.disabled = !s.canGoBack;
    fwdBtn.disabled = !s.canGoForward;
    relBtn.dataset.loading = s.loading ? '1' : '0';
    progressEl.className = s.loading ? 'on' : '';
  };
  window.ipc.postMessage(JSON.stringify({ type: 'ready' }));
</script>
</body>
</html>"#
}

/// `--portal` 独立 WebKit 子进程入口：从 stdin 读取 `PortalLaunchRequest` 并展示独立浏览器窗口
pub fn run_portal_process() -> Result<(), String> {
    use std::io::Read;
    use tao::dpi::{LogicalPosition, LogicalSize};
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::window::WindowBuilder;
    use wry::cookie::{Cookie, SameSite};
    use wry::{NewWindowResponse, PageLoadEvent, Rect, WebViewBuilder};

    let mut raw = String::new();
    std::io::stdin()
        .read_to_string(&mut raw)
        .map_err(|e| format!("读取 portal 参数失败：{e}"))?;
    let req: PortalLaunchRequest =
        serde_json::from_str(&raw).map_err(|e| format!("解析 portal 参数失败：{e}"))?;

    let event_loop = EventLoopBuilder::<PortalEvent>::with_user_event().build();
    let proxy_ipc = event_loop.create_proxy();
    let proxy_nav = event_loop.create_proxy();
    let proxy_title = event_loop.create_proxy();
    let proxy_load = event_loop.create_proxy();

    let (win_w, win_h) = (1240.0, 820.0);
    let window = WindowBuilder::new()
        .with_title(&req.title)
        .with_inner_size(LogicalSize::new(win_w, win_h))
        .with_min_inner_size(LogicalSize::new(480.0, 400.0))
        .build(&event_loop)
        .map_err(|e| format!("创建内置浏览器窗口失败：{e}"))?;

    let bar_bounds = Rect {
        position: LogicalPosition::new(0.0, 0.0).into(),
        size: LogicalSize::new(win_w, BAR_HEIGHT).into(),
    };
    let bar_webview = WebViewBuilder::new()
        .with_html(portal_bar_html())
        .with_bounds(bar_bounds)
        .with_ipc_handler(move |msg| {
            let Ok(v) = serde_json::from_str::<Value>(msg.body()) else {
                return;
            };
            match v.get("type").and_then(|x| x.as_str()) {
                Some("ready") => {
                    let _ = proxy_ipc.send_event(PortalEvent::BarReady);
                }
                Some("action") => {
                    let action = v
                        .get("action")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    let payload = v
                        .get("payload")
                        .and_then(|x| x.as_str())
                        .map(ToString::to_string);
                    let _ = proxy_ipc.send_event(PortalEvent::BarAction {
                        name: action,
                        payload,
                    });
                }
                _ => {}
            }
        })
        .build_as_child(&window)
        .map_err(|e| format!("创建工具条视图失败：{e}"))?;

    let content_bounds = Rect {
        position: LogicalPosition::new(0.0, BAR_HEIGHT).into(),
        size: LogicalSize::new(win_w, (win_h - BAR_HEIGHT).max(100.0)).into(),
    };

    let content_webview = WebViewBuilder::new()
        .with_url("about:blank")
        .with_incognito(true)
        .with_user_agent(&req.user_agent)
        .with_bounds(content_bounds)
        .with_navigation_handler(|nav_url| {
            if is_http_url(&nav_url) {
                record_outbound(&nav_url);
            }
            true
        })
        .with_new_window_req_handler(move |new_url, _| {
            if !is_http_url(&new_url) || opener_sensitive_regex().is_match(&new_url) {
                let _ = proxy_nav.send_event(PortalEvent::OpenExternal(new_url));
                return NewWindowResponse::Deny;
            }
            let _ = proxy_nav.send_event(PortalEvent::BarAction {
                name: "navigate".to_string(),
                payload: Some(new_url),
            });
            NewWindowResponse::Deny
        })
        .with_document_title_changed_handler(move |title| {
            let _ = proxy_title.send_event(PortalEvent::TitleChanged(title));
        })
        .with_on_page_load_handler(move |ev, u| match ev {
            PageLoadEvent::Started => {
                let _ = proxy_load.send_event(PortalEvent::PageLoadStarted(u));
            }
            PageLoadEvent::Finished => {
                let _ = proxy_load.send_event(PortalEvent::PageLoadFinished(u));
            }
        })
        .build_as_child(&window)
        .map_err(|e| format!("创建内容视图失败：{e}"))?;

    if !req.cookies.is_empty() {
        let _ = content_webview.clear_all_browsing_data();
        let domain = req
            .cookie_domain
            .clone()
            .unwrap_or_else(|| "app.kiro.dev".to_string());
        for c in &req.cookies {
            let cookie = Cookie::build((c.name.clone(), c.value.clone()))
                .domain(domain.clone())
                .path("/")
                .secure(true)
                .http_only(true)
                .same_site(SameSite::Lax)
                .build();
            let _ = content_webview.set_cookie(&cookie);
        }
    }

    let mut shell = PortalShellState {
        url: req.url.clone(),
        title: req.title.clone(),
        loading: true,
        failed_url: None,
        note: None,
        round: 1,
        load_gen: 0,
        history: Vec::new(),
        history_index: None,
    };

    let proxy_watch = event_loop.create_proxy();
    let schedule_watchdog = move |round: u64, attempt: usize, start_gen: u64, target: String| {
        let px = proxy_watch.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(LOAD_TIMEOUT_MS));
            let _ = px.send_event(PortalEvent::WatchdogCheck {
                round,
                attempt,
                start_gen,
                target,
            });
        });
    };

    let _ = content_webview.load_url(&req.url);
    schedule_watchdog(1, 1, 0, req.url.clone());

    let push_state = |bar: &wry::WebView, st: &PortalShellState| {
        if let Ok(json) = serde_json::to_string(&st.bar_state()) {
            let _ = bar.evaluate_script(&format!(
                "window.__PORTAL_SET_STATE__ && window.__PORTAL_SET_STATE__({json});"
            ));
        }
    };

    let proxy_menu = event_loop.create_proxy();
    muda::MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |ev| {
        let _ = proxy_menu.send_event(PortalEvent::MenuCommand(ev.id().as_ref().to_string()));
    })));

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                let _ = content_webview.clear_all_browsing_data();
                *control_flow = ControlFlow::Exit;
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => {
                let scale = window.scale_factor();
                let logical = size.to_logical::<f64>(scale);
                let w = logical.width.max(100.0);
                let h = logical.height.max(100.0);
                let _ = bar_webview.set_bounds(Rect {
                    position: LogicalPosition::new(0.0, 0.0).into(),
                    size: LogicalSize::new(w, BAR_HEIGHT).into(),
                });
                let _ = content_webview.set_bounds(Rect {
                    position: LogicalPosition::new(0.0, BAR_HEIGHT).into(),
                    size: LogicalSize::new(w, (h - BAR_HEIGHT).max(60.0)).into(),
                });
            }
            Event::UserEvent(pe) => match pe {
                PortalEvent::BarReady => {
                    push_state(&bar_webview, &shell);
                }
                PortalEvent::TitleChanged(t) => {
                    if !t.trim().is_empty() {
                        shell.title = t;
                        push_state(&bar_webview, &shell);
                    }
                }
                PortalEvent::PageLoadStarted(u) => {
                    if !u.starts_with("data:") && u != "about:blank" {
                        shell.url = u;
                    }
                    shell.loading = true;
                    push_state(&bar_webview, &shell);
                }
                PortalEvent::PageLoadFinished(u) => {
                    if !u.starts_with("data:") && u != "about:blank" {
                        shell.url = u.clone();
                        shell.record_visit(&u);
                    }
                    shell.loading = false;
                    shell.load_gen += 1;
                    shell.note = None;
                    push_state(&bar_webview, &shell);
                }
                PortalEvent::WatchdogCheck {
                    round,
                    attempt,
                    start_gen,
                    target,
                } => {
                    if shell.round != round {
                        return;
                    }
                    if shell.load_gen > start_gen && !shell.loading {
                        shell.note = None;
                        shell.failed_url = None;
                        push_state(&bar_webview, &shell);
                        return;
                    }
                    let _ = content_webview.evaluate_script("window.stop()");
                    if attempt < LOAD_ATTEMPTS {
                        shell.note = Some(format!(
                            "连接不上，正在重试（{}/{LOAD_ATTEMPTS}）…",
                            attempt + 1
                        ));
                        let next_gen = shell.load_gen;
                        push_state(&bar_webview, &shell);
                        let _ = content_webview.load_url(&target);
                        schedule_watchdog(round, attempt + 1, next_gen, target);
                    } else {
                        shell.note = None;
                        shell.loading = false;
                        shell.failed_url = Some(target.clone());
                        push_state(&bar_webview, &shell);
                        let html = error_html(&target, -7, "连接超时");
                        let data_url = format!(
                            "data:text/html;charset=utf-8,{}",
                            url_encode_component(&html)
                        );
                        let _ = content_webview.load_url(&data_url);
                    }
                }
                PortalEvent::OpenExternal(u) => {
                    let _ = open::that_detached(&u);
                }
                PortalEvent::MenuCommand(id) => {
                    if let Some(idx_str) = id.strip_prefix("pm-ip-") {
                        if let Ok(idx) = idx_str.parse::<usize>() {
                            if let Some(&(_, site)) = IP_LOOKUP_SITES.get(idx) {
                                shell.round += 1;
                                shell.loading = true;
                                shell.note = None;
                                let r = shell.round;
                                let g = shell.load_gen;
                                let _ = content_webview.load_url(site);
                                schedule_watchdog(r, 1, g, site.to_string());
                                push_state(&bar_webview, &shell);
                            }
                        }
                        return;
                    }
                    match id.as_str() {
                        "pm-reload" => {
                            let _ = content_webview.reload();
                        }
                        "pm-force" => {
                            let _ = content_webview.evaluate_script("location.reload()");
                        }
                        "pm-baidu" => {
                            shell.round += 1;
                            shell.loading = true;
                            let r = shell.round;
                            let g = shell.load_gen;
                            let _ = content_webview.load_url("https://www.baidu.com");
                            schedule_watchdog(r, 1, g, "https://www.baidu.com".to_string());
                            push_state(&bar_webview, &shell);
                        }
                        "pm-copy" => {
                            if let Ok(mut cb) = arboard::Clipboard::new() {
                                let _ = cb.set_text(shell.url.clone());
                            }
                        }
                        "pm-ext" => {
                            if is_http_url(&shell.url) {
                                let _ = open::that_detached(&shell.url);
                            }
                        }
                        "pm-devtools" => {
                            content_webview.open_devtools();
                        }
                        _ => {}
                    }
                }
                PortalEvent::BarAction { name, payload } => match name.as_str() {
                    "back" => {
                        if let Some(idx) = shell.history_index {
                            if idx > 0 {
                                shell.history_index = Some(idx - 1);
                            }
                        }
                        let _ = content_webview.evaluate_script("window.history.back()");
                        push_state(&bar_webview, &shell);
                    }
                    "forward" => {
                        if let Some(idx) = shell.history_index {
                            if idx + 1 < shell.history.len() {
                                shell.history_index = Some(idx + 1);
                            }
                        }
                        let _ = content_webview.evaluate_script("window.history.forward()");
                        push_state(&bar_webview, &shell);
                    }
                    "reload" => {
                        if let Some(failed) = shell.failed_url.take() {
                            shell.round += 1;
                            shell.loading = true;
                            let r = shell.round;
                            let g = shell.load_gen;
                            let _ = content_webview.load_url(&failed);
                            schedule_watchdog(r, 1, g, failed);
                            push_state(&bar_webview, &shell);
                        } else {
                            let _ = content_webview.reload();
                        }
                    }
                    "stop" => {
                        let _ = content_webview.evaluate_script("window.stop()");
                        shell.round += 1;
                        shell.loading = false;
                        push_state(&bar_webview, &shell);
                    }
                    "navigate" => {
                        let target = to_navigable_url(payload.as_deref().unwrap_or(""));
                        if !target.is_empty() {
                            shell.round += 1;
                            shell.loading = true;
                            shell.note = None;
                            shell.failed_url = None;
                            let r = shell.round;
                            let g = shell.load_gen;
                            let _ = content_webview.load_url(&target);
                            schedule_watchdog(r, 1, g, target);
                            push_state(&bar_webview, &shell);
                        }
                    }
                    "menu" => {
                        let menu = muda::Menu::new();
                        let _ = menu.append(&muda::MenuItem::with_id("pm-reload", "刷新", true, None));
                        let _ = menu.append(&muda::MenuItem::with_id(
                            "pm-force",
                            "强制重新加载（忽略缓存）",
                            true,
                            None,
                        ));
                        let _ = menu.append(&muda::PredefinedMenuItem::separator());
                        let ip_sub = muda::Submenu::new("IP 查询", true);
                        for (idx, &(lbl, _)) in IP_LOOKUP_SITES.iter().enumerate() {
                            let _ = ip_sub.append(&muda::MenuItem::with_id(
                                format!("pm-ip-{idx}"),
                                lbl,
                                true,
                                None,
                            ));
                        }
                        let _ = menu.append(&ip_sub);
                        let _ = menu.append(&muda::MenuItem::with_id("pm-baidu", "打开百度", true, None));
                        let _ = menu.append(&muda::PredefinedMenuItem::separator());
                        let _ = menu.append(&muda::MenuItem::with_id(
                            "pm-copy",
                            "复制链接",
                            !shell.url.is_empty() && !shell.url.starts_with("data:"),
                            None,
                        ));
                        let _ = menu.append(&muda::MenuItem::with_id(
                            "pm-ext",
                            "在默认浏览器中打开（不带登录态）",
                            is_http_url(&shell.url),
                            None,
                        ));
                        let _ = menu.append(&muda::PredefinedMenuItem::separator());
                        let _ = menu.append(&muda::MenuItem::with_id(
                            "pm-devtools",
                            "打开开发者工具",
                            true,
                            None,
                        ));
                        use muda::ContextMenu;
                        use wry::raw_window_handle::{self, HasWindowHandle};
                        let pos = payload
                            .as_deref()
                            .and_then(|s| serde_json::from_str::<Value>(s).ok())
                            .and_then(|v| {
                                Some(muda::dpi::Position::Logical(
                                    muda::dpi::LogicalPosition::new(
                                        v.get("x")?.as_f64()?,
                                        v.get("y")?.as_f64()?,
                                    ),
                                ))
                            });
                        if let Ok(wh) = window.window_handle() {
                            #[cfg(target_os = "macos")]
                            if let raw_window_handle::RawWindowHandle::AppKit(h) = wh.as_raw() {
                                unsafe {
                                    let _ = menu.show_context_menu_for_nsview(h.ns_view.as_ptr(), pos);
                                }
                            }
                            #[cfg(target_os = "windows")]
                            if let raw_window_handle::RawWindowHandle::Win32(h) = wh.as_raw() {
                                unsafe {
                                    let _ = menu.show_context_menu_for_hwnd(h.hwnd.get(), pos);
                                }
                            }
                            #[cfg(target_os = "linux")]
                            {
                                use tao::platform::unix::WindowExtUnix;
                                let _ = wh;
                                let _ = pos;
                                let _ = window.gtk_window();
                            }
                        }
                    }
                    _ => {}
                },
            },
            _ => {}
        }
    });
}
