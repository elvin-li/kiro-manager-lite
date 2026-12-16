// 用指定账号的凭证打开 Kiro 官网后台（带工具条的内置浏览器）
//
// 窗口结构（Tauri v2 Window + 两个子 Webview）：
//   Window (label = "portal-{n}")
//     ├─ Child Webview 1 (label = "portal-{n}-bar")     顶部工具条 (0, 0, w, 82)
//     └─ Child Webview 2 (label = "portal-{n}-content") 站点内容 (0, 82, w, h - 82), incognito
use crate::desktop::browser::is_http_url;
use crate::logging::log;
use crate::net::http_request;
use crate::net::outbound_log::record_outbound;
use crate::types::{accept_language_for, Account, DEFAULT_REGION};
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use tauri::menu::{Menu, MenuItemBuilder, PredefinedMenuItem, SubmenuBuilder};
use tauri::utils::config::BackgroundThrottlingPolicy;
use tauri::webview::cookie::{Cookie, SameSite};
use tauri::webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder};
use tauri::window::{Color, WindowBuilder};
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Runtime, WebviewUrl, WindowEvent,
};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_opener::OpenerExt;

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
static WINDOW_SEQ: AtomicU64 = AtomicU64::new(1);
static PORTAL_REGISTRY: OnceLock<Mutex<PortalRegistry>> = OnceLock::new();

#[derive(Default)]
struct PortalRegistry {
    windows: HashMap<String, PortalWindowMeta>,
    portal_main_label: Option<String>,
}

#[allow(dead_code)]
#[derive(Clone)]
struct PortalWindowMeta {
    window_label: String,
    bar_label: String,
    content_label: String,
    url: String,
    title: String,
    loading: bool,
    failed_url: Option<String>,
    note: Option<String>,
    round: u64,
    load_gen: u64,
    history: Vec<String>,
    history_index: Option<usize>,
    is_portal_main: bool,
    shown: bool,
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

fn registry() -> &'static Mutex<PortalRegistry> {
    PORTAL_REGISTRY.get_or_init(|| Mutex::new(PortalRegistry::default()))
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

fn opener_sensitive_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(accounts\.google\.|appleid\.apple\.com|github\.com/(login|sessions)|amazoncognito\.com|oauth|openid|/signin|/sso|saml)",
        )
        .unwrap()
    })
}

fn portal_window_size<R: Runtime>(app: &AppHandle<R>) -> (f64, f64) {
    if let Ok(Some(monitor)) = app.primary_monitor() {
        let scale = monitor.scale_factor();
        let wa = monitor.work_area().size.to_logical::<f64>(scale);
        let w = wa.width.sub_or_zero(80.0).max(900.0).min(1600.0);
        let h = wa.height.sub_or_zero(80.0).max(600.0).min(1200.0);
        return (w, h);
    }
    (1280.0, 840.0)
}

trait SubOrZero {
    fn sub_or_zero(self, rhs: f64) -> f64;
}

impl SubOrZero for f64 {
    fn sub_or_zero(self, rhs: f64) -> f64 {
        if self > rhs {
            self - rhs
        } else {
            0.0
        }
    }
}

fn build_bar_state(meta: &PortalWindowMeta) -> PortalBarState {
    let idx = meta.history_index.unwrap_or(0);
    let can_go_back = !meta.history.is_empty() && idx > 0;
    let can_go_forward = !meta.history.is_empty() && idx + 1 < meta.history.len();
    PortalBarState {
        url: meta.url.clone(),
        title: meta.title.clone(),
        can_go_back,
        can_go_forward,
        loading: meta.loading,
        note: meta.note.clone(),
    }
}

fn push_bar_state<R: Runtime>(app: &AppHandle<R>, window_label: &str) {
    let state_opt = {
        let reg = registry().lock().unwrap();
        reg.windows.get(window_label).map(build_bar_state)
    };
    if let Some(state) = state_opt {
        let _ = app.emit(&format!("portal-bar:state:{window_label}"), state);
    }
}

fn record_history_visit(meta: &mut PortalWindowMeta, url: &str) {
    if url.is_empty() || url.starts_with("data:") || url == "about:blank" {
        return;
    }
    if let Some(idx) = meta.history_index {
        if meta.history.get(idx).map(String::as_str) == Some(url) {
            return;
        }
        if idx > 0 && meta.history.get(idx - 1).map(String::as_str) == Some(url) {
            meta.history_index = Some(idx - 1);
            return;
        }
        if meta.history.get(idx + 1).map(String::as_str) == Some(url) {
            meta.history_index = Some(idx + 1);
            return;
        }
        meta.history.truncate(idx + 1);
    }
    meta.history.push(url.to_string());
    meta.history_index = Some(meta.history.len() - 1);
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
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
<meta http-equiv="Content-Security-Policy"
      content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'" />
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

fn url_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn load_with_watchdog<R: Runtime>(app: &AppHandle<R>, window_label: &str, target_url: &str) {
    let target = target_url.to_string();
    let (my_round, content_label) = {
        let mut reg = registry().lock().unwrap();
        let Some(meta) = reg.windows.get_mut(window_label) else {
            return;
        };
        meta.round += 1;
        meta.failed_url = None;
        meta.note = None;
        meta.loading = true;
        if !target.starts_with("data:") {
            meta.url = target.clone();
        }
        (meta.round, meta.content_label.clone())
    };
    push_bar_state(app, window_label);

    let app_handle = app.clone();
    let wlabel = window_label.to_string();

    tauri::async_runtime::spawn(async move {
        let Ok(parsed_url) = url::Url::parse(&target) else {
            return;
        };

        for attempt in 1..=LOAD_ATTEMPTS {
            let start_gen = {
                let reg = registry().lock().unwrap();
                let Some(meta) = reg.windows.get(&wlabel) else {
                    return;
                };
                if meta.round != my_round {
                    return;
                }
                meta.load_gen
            };

            let Some(content) = app_handle.get_webview(&content_label) else {
                return;
            };
            if content.navigate(parsed_url.clone()).is_err() {
                return;
            }

            let deadline =
                tokio::time::Instant::now() + std::time::Duration::from_millis(LOAD_TIMEOUT_MS);
            let mut finished = false;
            while tokio::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                let reg = registry().lock().unwrap();
                let Some(meta) = reg.windows.get(&wlabel) else {
                    return;
                };
                if meta.round != my_round {
                    return;
                }
                if meta.load_gen > start_gen && !meta.loading {
                    finished = true;
                    break;
                }
            }

            if finished {
                let mut reg = registry().lock().unwrap();
                if let Some(meta) = reg.windows.get_mut(&wlabel) {
                    if meta.round == my_round {
                        meta.note = None;
                        meta.failed_url = None;
                    }
                }
                drop(reg);
                push_bar_state(&app_handle, &wlabel);
                return;
            }

            // Still loading or stalled: abort current navigation
            if let Some(content) = app_handle.get_webview(&content_label) {
                let _ = content.eval("window.stop()");
            }

            if attempt < LOAD_ATTEMPTS {
                {
                    let mut reg = registry().lock().unwrap();
                    if let Some(meta) = reg.windows.get_mut(&wlabel) {
                        if meta.round != my_round {
                            return;
                        }
                        meta.note = Some(format!(
                            "连接不上，正在重试（{}/{LOAD_ATTEMPTS}）…",
                            attempt + 1
                        ));
                    }
                }
                push_bar_state(&app_handle, &wlabel);
            } else {
                {
                    let mut reg = registry().lock().unwrap();
                    if let Some(meta) = reg.windows.get_mut(&wlabel) {
                        if meta.round != my_round {
                            return;
                        }
                        meta.note = None;
                        meta.loading = false;
                        meta.failed_url = Some(target.clone());
                    }
                }
                push_bar_state(&app_handle, &wlabel);

                let html = error_html(&target, -7, "连接超时");
                let data_url = format!(
                    "data:text/html;charset=utf-8,{}",
                    url_encode_component(&html)
                );
                if let (Some(content), Ok(u)) = (
                    app_handle.get_webview(&content_label),
                    url::Url::parse(&data_url),
                ) {
                    let _ = content.navigate(u);
                }
                return;
            }
        }
    });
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

/// 创建带工具条的内置浏览器窗口（不得在主线程同步调用，须在 async / 后台线程调用）
fn create_browser_shell<R: Runtime>(
    app: &AppHandle<R>,
    title: &str,
    is_portal_main: bool,
) -> Result<String, String> {
    let seq = WINDOW_SEQ.fetch_add(1, Ordering::Relaxed);
    let window_label = format!("portal-{seq}");
    let bar_label = format!("{window_label}-bar");
    let content_label = format!("{window_label}-content");

    let (w, h) = portal_window_size(app);

    let mut win_builder = WindowBuilder::new(app, &window_label)
        .title(title)
        .inner_size(w, h)
        .min_inner_size(480.0, 400.0)
        .visible(false)
        .background_color(Color(0xff, 0xff, 0xff, 0xff));

    #[cfg(target_os = "macos")]
    {
        win_builder = win_builder
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true);
    }

    let win = win_builder.build().map_err(|e| e.to_string())?;

    {
        let mut reg = registry().lock().unwrap();
        reg.windows.insert(
            window_label.clone(),
            PortalWindowMeta {
                window_label: window_label.clone(),
                bar_label: bar_label.clone(),
                content_label: content_label.clone(),
                url: String::new(),
                title: title.to_string(),
                loading: false,
                failed_url: None,
                note: None,
                round: 0,
                load_gen: 0,
                history: Vec::new(),
                history_index: None,
                is_portal_main,
                shown: false,
            },
        );
        if is_portal_main {
            reg.portal_main_label = Some(window_label.clone());
        }
    }

    let bar_builder = WebviewBuilder::new(&bar_label, WebviewUrl::App("portal-bar.html".into()))
        .background_color(Color(0xf6, 0xf7, 0xf9, 0xff));

    let bar_webview = win
        .add_child(
            bar_builder,
            LogicalPosition::new(0.0, 0.0),
            LogicalSize::new(w, BAR_HEIGHT),
        )
        .map_err(|e| e.to_string())?;

    let app_for_nav = app.clone();
    let app_for_new = app.clone();
    let app_for_title = app.clone();
    let app_for_load = app.clone();
    let wlabel_for_title = window_label.clone();
    let wlabel_for_load = window_label.clone();

    let blank_url: url::Url = "about:blank".parse().unwrap();
    let content_builder = WebviewBuilder::new(&content_label, WebviewUrl::External(blank_url))
        .incognito(true)
        .user_agent(&in_app_chrome_user_agent())
        .background_color(Color(0xff, 0xff, 0xff, 0xff))
        .background_throttling(BackgroundThrottlingPolicy::Disabled)
        .on_navigation(move |nav_url| {
            let s = nav_url.as_str();
            if is_http_url(s) {
                record_outbound(s);
            }
            true
        })
        .on_new_window(move |new_url, _features| {
            let u = new_url.to_string();
            if !is_http_url(&u) {
                let _ = app_for_new.opener().open_url(&u, None::<&str>);
                return NewWindowResponse::Deny;
            }
            if opener_sensitive_regex().is_match(&u) {
                return NewWindowResponse::Allow;
            }
            let app_spawn = app_for_new.clone();
            tauri::async_runtime::spawn(async move {
                let _ = open_in_app_url(&app_spawn, &u, Some("Kiro 官网")).await;
            });
            NewWindowResponse::Deny
        })
        .on_document_title_changed(move |_webview, new_title| {
            {
                let mut reg = registry().lock().unwrap();
                if let Some(meta) = reg.windows.get_mut(&wlabel_for_title) {
                    meta.title = new_title.clone();
                }
            }
            if let Some(w) = app_for_title.get_window(&wlabel_for_title) {
                let _ = w.set_title(&new_title);
            }
            push_bar_state(&app_for_title, &wlabel_for_title);
        })
        .on_page_load(move |webview, payload| {
            let page_url = payload.url().to_string();
            let is_data = page_url.starts_with("data:");
            let is_blank = page_url == "about:blank";
            match payload.event() {
                PageLoadEvent::Started => {
                    if !is_blank {
                        let mut reg = registry().lock().unwrap();
                        if let Some(meta) = reg.windows.get_mut(&wlabel_for_load) {
                            meta.loading = true;
                            if !is_data {
                                meta.url = page_url.clone();
                            }
                        }
                        drop(reg);
                        push_bar_state(&app_for_load, &wlabel_for_load);
                    }
                }
                PageLoadEvent::Finished => {
                    let current_url = webview
                        .url()
                        .map(|u| u.to_string())
                        .unwrap_or(page_url);
                    if current_url != "about:blank" {
                        if is_http_url(&current_url) {
                            record_outbound(&current_url);
                        }
                        let mut reg = registry().lock().unwrap();
                        if let Some(meta) = reg.windows.get_mut(&wlabel_for_load) {
                            meta.loading = false;
                            meta.load_gen += 1;
                            if !current_url.starts_with("data:") {
                                meta.url = current_url.clone();
                                meta.failed_url = None;
                                meta.note = None;
                                record_history_visit(meta, &current_url);
                            }
                        }
                        drop(reg);
                        push_bar_state(&app_for_load, &wlabel_for_load);
                    }
                }
            }
        });

    let content_webview = win
        .add_child(
            content_builder,
            LogicalPosition::new(0.0, BAR_HEIGHT),
            LogicalSize::new(w, (h - BAR_HEIGHT).max(0.0)),
        )
        .map_err(|e| e.to_string())?;

    // Sync resize + cleanup on Destroyed
    let win_for_events = win.clone();
    let bar_for_resize = bar_webview.clone();
    let content_for_resize = content_webview.clone();
    let wlabel_for_events = window_label.clone();

    win.on_window_event(move |event| match event {
        WindowEvent::Resized(physical) => {
            let scale = win_for_events.scale_factor().unwrap_or(1.0);
            let logical = physical.to_logical::<f64>(scale);
            let _ = bar_for_resize.set_position(LogicalPosition::new(0.0, 0.0));
            let _ = bar_for_resize.set_size(LogicalSize::new(logical.width, BAR_HEIGHT));
            let _ = content_for_resize.set_position(LogicalPosition::new(0.0, BAR_HEIGHT));
            let _ = content_for_resize.set_size(LogicalSize::new(
                logical.width,
                (logical.height - BAR_HEIGHT).max(0.0),
            ));
        }
        WindowEvent::Destroyed => {
            let mut reg = registry().lock().unwrap();
            reg.windows.remove(&wlabel_for_events);
            if reg.portal_main_label.as_deref() == Some(&wlabel_for_events) {
                reg.portal_main_label = None;
            }
        }
        _ => {}
    });

    // Fallback reveal timer (600ms) in case portal_bar_ready hasn't fired yet
    let app_reveal = app_for_nav;
    let wlabel_reveal = window_label.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        reveal_portal_window(&app_reveal, &wlabel_reveal);
    });

    Ok(window_label)
}

fn reveal_portal_window<R: Runtime>(app: &AppHandle<R>, window_label: &str) {
    let should_show = {
        let mut reg = registry().lock().unwrap();
        let Some(meta) = reg.windows.get_mut(window_label) else {
            return;
        };
        if meta.shown {
            false
        } else {
            meta.shown = true;
            true
        }
    };
    if should_show {
        if let Some(win) = app.get_window(window_label) {
            let _ = win.show();
        }
    }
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

/// 以指定账号的凭证打开 Kiro 官网后台（复用主门户窗口，重写 cookie 后加载）
pub async fn open_account_portal<R: Runtime>(
    app: &AppHandle<R>,
    account: Account,
) -> Result<Value, String> {
    let access_token = account.credentials.access_token.trim().to_string();
    let refresh_token = account.credentials.refresh_token.trim().to_string();
    if access_token.is_empty() && refresh_token.is_empty() {
        return Err("账号缺少凭证，无法登录官网".to_string());
    }

    let profile_arn = resolve_portal_arn(&account).await;
    let title = format!("Kiro 官网 - {}", account.email);

    let existing_main = {
        let reg = registry().lock().unwrap();
        reg.portal_main_label.clone()
    };

    let window_label = match existing_main {
        Some(lbl) if app.get_window(&lbl).is_some() => lbl,
        _ => {
            let app_c = app.clone();
            let title_c = title.clone();
            tokio::task::spawn_blocking(move || create_browser_shell(&app_c, &title_c, true))
                .await
                .map_err(|e| e.to_string())??
        }
    };

    if let Some(win) = app.get_window(&window_label) {
        let _ = win.set_title(&title);
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }

    let content_label = {
        let reg = registry().lock().unwrap();
        reg.windows
            .get(&window_label)
            .map(|m| m.content_label.clone())
            .ok_or_else(|| "无法创建官网窗口".to_string())?
    };

    {
        let content = app
            .get_webview(&content_label)
            .ok_or_else(|| "官网内容视图不可用".to_string())?;
        // 清空残留登录态，避免切号后仍以旧身份渲染
        let _ = content.clear_all_browsing_data();
    }
    // WKWebsiteDataStore.removeDataOfTypes 在 macOS 上异步完成，短暂让出后再写新 Cookie
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let content = app
        .get_webview(&content_label)
        .ok_or_else(|| "官网内容视图不可用".to_string())?;

    let mut cookies_to_set: Vec<(&str, String)> = Vec::new();
    if !account.idp.is_empty() {
        cookies_to_set.push(("Idp", account.idp.clone()));
    }
    if !access_token.is_empty() {
        cookies_to_set.push(("AccessToken", access_token));
    }
    if !refresh_token.is_empty() {
        cookies_to_set.push(("RefreshToken", refresh_token));
    }
    if !profile_arn.is_empty() {
        cookies_to_set.push(("ProfileArn", profile_arn));
    }

    for (name, value) in cookies_to_set {
        let cookie = Cookie::build((name, value))
            .domain("app.kiro.dev")
            .path("/")
            .secure(true)
            .http_only(true)
            .same_site(SameSite::Lax)
            .build();
        if let Err(e) = content.set_cookie(cookie) {
            log(
                "warn",
                &format!("[KiroPortal] set_cookie({name}) failed: {e}"),
            );
        }
    }

    load_with_watchdog(app, &window_label, PORTAL_ORIGIN);
    log(
        "info",
        &format!("[KiroPortal] 已以 {} 的身份打开官网后台", account.email),
    );

    Ok(json!({ "url": PORTAL_ORIGIN }))
}

/// 用内置浏览器打开任意 http(s) 链接（Stripe 账单 / 结算页等，每次新开窗口）
pub async fn open_in_app_url<R: Runtime>(
    app: &AppHandle<R>,
    url: &str,
    title: Option<&str>,
) -> Result<Value, String> {
    let trimmed = url.trim();
    if !is_http_url(trimmed) {
        return Err("只支持 http(s) 链接".to_string());
    }
    let win_title = title.filter(|s| !s.is_empty()).unwrap_or("Kiro").to_string();
    let app_c = app.clone();
    let window_label =
        tokio::task::spawn_blocking(move || create_browser_shell(&app_c, &win_title, false))
            .await
            .map_err(|e| e.to_string())??;
    load_with_watchdog(app, &window_label, trimmed);
    if let Some(win) = app.get_window(&window_label) {
        let _ = win.show();
        let _ = win.set_focus();
    }
    Ok(json!({ "url": trimmed }))
}

/// 工具条就绪后推送初始状态并确保窗口显示
pub fn portal_bar_ready<R: Runtime>(app: &AppHandle<R>, window_label: &str) {
    reveal_portal_window(app, window_label);
    push_bar_state(app, window_label);
}

/// 工具条按钮与地址栏动作分发
pub fn portal_bar_action<R: Runtime>(
    app: &AppHandle<R>,
    window_label: &str,
    name: &str,
    payload: Option<&str>,
) {
    let meta_opt = {
        let reg = registry().lock().unwrap();
        reg.windows.get(window_label).cloned()
    };
    let Some(meta) = meta_opt else {
        return;
    };
    let Some(content) = app.get_webview(&meta.content_label) else {
        return;
    };

    match name {
        "back" => {
            {
                let mut reg = registry().lock().unwrap();
                if let Some(m) = reg.windows.get_mut(window_label) {
                    if let Some(idx) = m.history_index {
                        if idx > 0 {
                            m.history_index = Some(idx - 1);
                        }
                    }
                }
            }
            let _ = content.eval("window.history.back()");
            push_bar_state(app, window_label);
        }
        "forward" => {
            {
                let mut reg = registry().lock().unwrap();
                if let Some(m) = reg.windows.get_mut(window_label) {
                    if let Some(idx) = m.history_index {
                        if idx + 1 < m.history.len() {
                            m.history_index = Some(idx + 1);
                        }
                    }
                }
            }
            let _ = content.eval("window.history.forward()");
            push_bar_state(app, window_label);
        }
        "reload" => {
            if let Some(failed) = meta.failed_url {
                load_with_watchdog(app, window_label, &failed);
            } else {
                let _ = content.reload();
            }
        }
        "stop" => {
            let _ = content.eval("window.stop()");
            {
                let mut reg = registry().lock().unwrap();
                if let Some(m) = reg.windows.get_mut(window_label) {
                    m.round += 1;
                    m.loading = false;
                }
            }
            push_bar_state(app, window_label);
        }
        "navigate" => {
            let target = to_navigable_url(payload.unwrap_or(""));
            if !target.is_empty() {
                load_with_watchdog(app, window_label, &target);
            }
        }
        "menu" => {
            popup_bar_menu(app, window_label, &meta, payload);
        }
        _ => {}
    }
}

fn parse_anchor(payload: Option<&str>) -> Option<(f64, f64)> {
    let raw = payload?;
    let val: Value = serde_json::from_str(raw).ok()?;
    let x = val.get("x")?.as_f64()?;
    let y = val.get("y")?.as_f64()?;
    if x.is_finite() && y.is_finite() {
        Some((x.max(0.0), y.max(0.0)))
    } else {
        None
    }
}

fn popup_bar_menu<R: Runtime>(
    app: &AppHandle<R>,
    window_label: &str,
    meta: &PortalWindowMeta,
    payload: Option<&str>,
) {
    let Some(win) = app.get_window(window_label) else {
        let _ = app.emit(&format!("portal-bar:menu-closed:{window_label}"), ());
        return;
    };
    let Some(content) = app.get_webview(&meta.content_label) else {
        let _ = app.emit(&format!("portal-bar:menu-closed:{window_label}"), ());
        return;
    };

    let url = content
        .url()
        .map(|u| u.to_string())
        .unwrap_or_else(|_| meta.url.clone());

    let Ok(menu) = Menu::new(app) else {
        let _ = app.emit(&format!("portal-bar:menu-closed:{window_label}"), ());
        return;
    };

    let c_reload = content.clone();
    if let Ok(item) = MenuItemBuilder::new("刷新")
        .handler(move |_, _| {
            let _ = c_reload.reload();
        })
        .build(app)
    {
        let _ = menu.append(&item);
    }

    let c_force = content.clone();
    if let Ok(item) = MenuItemBuilder::new("强制重新加载（忽略缓存）")
        .handler(move |_, _| {
            let _ = c_force.eval("location.reload()");
        })
        .build(app)
    {
        let _ = menu.append(&item);
    }

    if let Ok(sep) = PredefinedMenuItem::separator(app) {
        let _ = menu.append(&sep);
    }

    let mut ip_sub_builder = SubmenuBuilder::new(app, "IP 查询");
    for &(label, site) in IP_LOOKUP_SITES {
        let app_ip = app.clone();
        if let Ok(ip_item) = MenuItemBuilder::new(label)
            .handler(move |_, _| {
                let app_spawn = app_ip.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = open_in_app_url(&app_spawn, site, Some("Kiro 官网")).await;
                });
            })
            .build(app)
        {
            ip_sub_builder = ip_sub_builder.item(&ip_item);
        }
    }
    if let Ok(ip_sub) = ip_sub_builder.build() {
        let _ = menu.append(&ip_sub);
    }

    let app_baidu = app.clone();
    if let Ok(item) = MenuItemBuilder::new("打开百度")
        .handler(move |_, _| {
            let app_spawn = app_baidu.clone();
            tauri::async_runtime::spawn(async move {
                let _ = open_in_app_url(&app_spawn, "https://www.baidu.com", Some("Kiro 官网"))
                    .await;
            });
        })
        .build(app)
    {
        let _ = menu.append(&item);
    }

    if let Ok(sep) = PredefinedMenuItem::separator(app) {
        let _ = menu.append(&sep);
    }

    let copy_enabled = !url.is_empty() && !url.starts_with("data:");
    let url_copy = url.clone();
    let app_copy = app.clone();
    if let Ok(item) = MenuItemBuilder::new("复制链接")
        .enabled(copy_enabled)
        .handler(move |_, _| {
            let _ = app_copy.clipboard().write_text(url_copy.clone());
        })
        .build(app)
    {
        let _ = menu.append(&item);
    }

    let ext_enabled = is_http_url(&url);
    let url_ext = url.clone();
    let app_ext = app.clone();
    if let Ok(item) = MenuItemBuilder::new("在默认浏览器中打开（不带登录态）")
        .enabled(ext_enabled)
        .handler(move |_, _| {
            let _ = app_ext.opener().open_url(&url_ext, None::<&str>);
        })
        .build(app)
    {
        let _ = menu.append(&item);
    }

    if let Ok(sep) = PredefinedMenuItem::separator(app) {
        let _ = menu.append(&sep);
    }

    let devtools_label = if content.is_devtools_open() {
        "关闭开发者工具"
    } else {
        "打开开发者工具"
    };
    let c_dev = content.clone();
    if let Ok(item) = MenuItemBuilder::new(devtools_label)
        .handler(move |_, _| {
            if c_dev.is_devtools_open() {
                c_dev.close_devtools();
            } else {
                c_dev.open_devtools();
            }
        })
        .build(app)
    {
        let _ = menu.append(&item);
    }

    if let Some((x, y)) = parse_anchor(payload) {
        let _ = win.popup_menu_at(&menu, LogicalPosition::new(x, y));
    } else {
        let _ = win.popup_menu(&menu);
    }

    let _ = app.emit(&format!("portal-bar:menu-closed:{window_label}"), ());
}

/// 关闭全部内置浏览器窗口（应用退出时调用）
pub fn close_portal_windows<R: Runtime>(app: &AppHandle<R>) {
    let labels: Vec<String> = {
        let mut reg = registry().lock().unwrap();
        let list: Vec<String> = reg.windows.keys().cloned().collect();
        reg.windows.clear();
        reg.portal_main_label = None;
        list
    };
    for lbl in labels {
        if let Some(win) = app.get_window(&lbl) {
            let _ = win.close();
        }
    }
}
