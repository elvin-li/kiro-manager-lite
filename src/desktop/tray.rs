// 系统托盘（macOS 菜单栏 / Windows & Linux 通知区）：展示当前账号信息，提供刷新 / 切号 / 显示窗口 / 退出
use crate::desktop::menu::ensure_menu_event_handler;
use crate::desktop::window_mac::show_and_focus_main_window;
use crate::events::{emit, AppEvent};
use crate::i18n::{current_language, t, t_fmt, tr};
use crate::logging::log;
use crate::store::{get_account_data_arc, get_settings};
use crate::types::{is_account_trashed, TraySnapshot};
use crate::utils::now_ms;
use image::imageops::FilterType;
use muda::{Icon as MudaIcon, IconMenuItem, Menu, MenuItem, PredefinedMenuItem};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tray_icon::TrayIconEvent;
#[cfg(not(target_os = "macos"))]
use tray_icon::{MouseButton, MouseButtonState};
use tray_icon::{Icon as TrayNativeIcon, TrayIcon, TrayIconBuilder};

const TRAY_ID: &str = "kiro-tray";

static ICON_ACCOUNT: &[u8] = include_bytes!("../../resources/tray/account.png");
static ICON_APP: &[u8] = include_bytes!("../../resources/tray/app.png");
static ICON_COPY: &[u8] = include_bytes!("../../resources/tray/copy.png");
static ICON_OFFLINE: &[u8] = include_bytes!("../../resources/tray/offline.png");
static ICON_OK: &[u8] = include_bytes!("../../resources/tray/ok.png");
static ICON_ONLINE: &[u8] = include_bytes!("../../resources/tray/online.png");
static ICON_QUIT: &[u8] = include_bytes!("../../resources/tray/quit.png");
static ICON_REFRESH: &[u8] = include_bytes!("../../resources/tray/refresh.png");
static ICON_SWITCH: &[u8] = include_bytes!("../../resources/tray/switch.png");
static ICON_USAGE: &[u8] = include_bytes!("../../resources/tray/usage.png");
static ICON_WARNING: &[u8] = include_bytes!("../../resources/tray/warning.png");
static ICON_WINDOW: &[u8] = include_bytes!("../../resources/tray/window.png");

static SNAPSHOT: OnceLock<Mutex<TraySnapshot>> = OnceLock::new();
static LAST_SNAPSHOT_KEY: OnceLock<Mutex<String>> = OnceLock::new();
static RGBA_CACHE: OnceLock<Mutex<HashMap<String, (Vec<u8>, u32)>>> = OnceLock::new();

thread_local! {
    static TRAY_HANDLE: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
}

fn snapshot_state() -> &'static Mutex<TraySnapshot> {
    SNAPSHOT.get_or_init(|| Mutex::new(TraySnapshot::default()))
}

fn last_snapshot_key() -> &'static Mutex<String> {
    LAST_SNAPSHOT_KEY.get_or_init(|| Mutex::new(String::new()))
}

fn raw_icon_bytes(name: &str) -> &'static [u8] {
    match name {
        "account" => ICON_ACCOUNT,
        "app" => ICON_APP,
        "copy" => ICON_COPY,
        "offline" => ICON_OFFLINE,
        "ok" => ICON_OK,
        "online" => ICON_ONLINE,
        "quit" => ICON_QUIT,
        "refresh" => ICON_REFRESH,
        "switch" => ICON_SWITCH,
        "usage" => ICON_USAGE,
        "warning" => ICON_WARNING,
        "window" => ICON_WINDOW,
        _ => ICON_APP,
    }
}

fn load_resized_rgba(name: &str, size: u32) -> Option<(Vec<u8>, u32)> {
    let key = format!("{name}@{size}");
    let cache = RGBA_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(cached) = cache.lock().unwrap().get(&key) {
        return Some(cached.clone());
    }
    let decoded = image::load_from_memory(raw_icon_bytes(name)).ok()?;
    let resized = decoded.resize_exact(size, size, FilterType::Lanczos3);
    let rgba = resized.into_rgba8().into_raw();
    let entry = (rgba, size);
    cache.lock().unwrap().insert(key, entry.clone());
    Some(entry)
}

fn menu_icon(name: &str) -> Option<MudaIcon> {
    let size = if cfg!(target_os = "macos") { 32 } else { 16 };
    let (rgba, dim) = load_resized_rgba(name, size)?;
    MudaIcon::from_rgba(rgba, dim, dim).ok()
}

fn tray_app_icon() -> Option<TrayNativeIcon> {
    let size = if cfg!(target_os = "macos") { 36 } else { 32 };
    let (rgba, dim) = load_resized_rgba("app", size)?;
    TrayNativeIcon::from_rgba(rgba, dim, dim).ok()
}

fn format_credit(v: f64) -> String {
    if (v.fract()).abs() < 1e-6 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn mask_email_privacy(email: &str) -> String {
    let Some((local, domain)) = email.split_once('@') else {
        if email.chars().count() <= 3 {
            return "***".to_string();
        }
        let prefix: String = email.chars().take(2).collect();
        return format!("{prefix}***");
    };
    let head: String = local.chars().take(2).collect();
    format!("{head}***@{domain}")
}

fn idp_text(idp: &str) -> &'static str {
    match idp {
        "BuilderId" => "Builder ID",
        "Enterprise" => "Enterprise",
        "Google" => "Google",
        "Github" => "GitHub",
        _ => "Kiro",
    }
}

fn status_text(status: &str) -> String {
    match status {
        "active" => t("app.statusNormal"),
        "expired" => t("app.statusExpired"),
        "banned" => t("app.statusBanned"),
        "exhausted" => tr("app.statusExhausted", "额度耗尽"),
        "error" => t("app.statusError"),
        _ => t("app.statusUnchecked"),
    }
}

fn token_life_text(expires_at: i64) -> String {
    if expires_at <= 0 {
        return t("app.trayUnknown");
    }
    let diff = expires_at - now_ms();
    if diff <= 0 {
        return t("app.tokenExpired");
    }
    let minutes = (diff + 59_999) / 60_000;
    if minutes < 60 {
        t_fmt("app.tokenMinutesLeft", &[("count", &minutes.to_string())])
    } else {
        t_fmt(
            "app.tokenHoursLeft",
            &[("count", &(minutes / 60).to_string())],
        )
    }
}

/// 从本地持久化存储实时生成托盘摘要
pub fn compute_tray_snapshot() -> TraySnapshot {
    let data = get_account_data_arc();
    let settings = get_settings();
    let privacy_email =
        settings.privacy_mode && settings.account_privacy_fields.iter().any(|f| f == "email");

    let mut total = 0usize;
    let mut switchable = 0usize;
    let mut active_acc = None;

    for acc in &data.accounts {
        let trashed = is_account_trashed(acc);
        if !trashed {
            total += 1;
            if acc.status == "active" && !acc.is_active {
                switchable += 1;
            }
        }
        if acc.is_active {
            active_acc = Some(acc);
        }
    }

    let Some(active) = active_acc else {
        return TraySnapshot {
            total,
            switchable,
            ..Default::default()
        };
    };

    let email = if privacy_email {
        mask_email_privacy(&active.email)
    } else {
        active.email.clone()
    };

    let sub = active
        .subscription
        .title
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&active.subscription.sub_type)
        .to_string();

    let usage_current = if settings.usage_precision {
        (active.usage.current * 100.0).round() / 100.0
    } else {
        active.usage.current.round()
    };

    TraySnapshot {
        total,
        switchable,
        email: Some(email),
        idp: Some(idp_text(&active.idp).to_string()),
        subscription: Some(sub),
        status: Some(status_text(&active.status)),
        healthy: Some(active.status == "active"),
        usage_current: Some(usage_current),
        usage_limit: Some(active.usage.limit),
        days_remaining: active.subscription.days_remaining,
        token_life: Some(token_life_text(active.credentials.expires_at)),
    }
}

fn append_disabled(menu: &Menu, id: &str, label: &str, icon_name: Option<&str>) {
    if let Some(icon) = icon_name.and_then(menu_icon) {
        let item = IconMenuItem::with_id(id, label, false, Some(icon), None);
        let _ = menu.append(&item);
    } else {
        let item = MenuItem::with_id(id, label, false, None);
        let _ = menu.append(&item);
    }
}

fn append_action(menu: &Menu, id: &str, label: &str, icon_name: &str, enabled: bool) {
    if let Some(icon) = menu_icon(icon_name) {
        let item = IconMenuItem::with_id(id, label, enabled, Some(icon), None);
        let _ = menu.append(&item);
    } else {
        let item = MenuItem::with_id(id, label, enabled, None);
        let _ = menu.append(&item);
    }
}

fn snapshot_cache_key(snap: &TraySnapshot) -> String {
    format!(
        "{}|{}",
        current_language(),
        serde_json::to_string(snap).unwrap_or_default()
    )
}

fn build_menu(snap: &TraySnapshot) -> Menu {
    let menu = Menu::new();
    let version = env!("CARGO_PKG_VERSION");
    append_disabled(
        &menu,
        "tray-version",
        &format!("Kiro Manager Lite v{version}"),
        Some("app"),
    );
    let _ = menu.append(&PredefinedMenuItem::separator());

    let email = snap.email.as_deref().filter(|s| !s.is_empty());
    if let Some(addr) = email {
        append_disabled(
            &menu,
            "tray-login-status",
            &t_fmt("app.traySignedIn", &[("email", addr)]),
            Some("online"),
        );
    } else {
        append_disabled(
            &menu,
            "tray-login-status",
            &t("app.traySignedOut"),
            Some("offline"),
        );
    }
    let _ = menu.append(&PredefinedMenuItem::separator());

    if let Some(addr) = email {
        let unknown = t("app.trayUnknown");
        append_disabled(
            &menu,
            "tray-account-hdr",
            &t("app.trayCurrentAccount"),
            Some("account"),
        );
        append_disabled(&menu, "tray-account-email", &format!("   {addr}"), None);
        let idp = snap.idp.as_deref().unwrap_or(&unknown);
        let sub = snap.subscription.as_deref().unwrap_or(&unknown);
        let status = snap.status.as_deref().unwrap_or(&unknown);
        let health_icon = if snap.healthy.unwrap_or(false) {
            "ok"
        } else {
            "warning"
        };
        append_disabled(
            &menu,
            "tray-account-info",
            &format!(
                "   {}",
                t_fmt(
                    "app.trayIdentity",
                    &[("idp", idp), ("subscription", sub), ("status", status)]
                )
            ),
            Some(health_icon),
        );
        if let Some(limit) = snap.usage_limit.filter(|&v| v > 0.0) {
            let cur = snap.usage_current.unwrap_or(0.0);
            append_disabled(
                &menu,
                "tray-account-usage",
                &format!(
                    "   {}",
                    t_fmt(
                        "app.trayUsage",
                        &[
                            ("current", &format_credit(cur)),
                            ("limit", &format_credit(limit)),
                        ]
                    )
                ),
                Some("usage"),
            );
        }
        if let Some(days) = snap.days_remaining {
            append_disabled(
                &menu,
                "tray-account-sub",
                &format!(
                    "   {}",
                    t_fmt("app.trayDaysLeft", &[("days", &days.to_string())])
                ),
                Some("usage"),
            );
        }
        if let Some(life) = snap.token_life.as_deref().filter(|s| !s.is_empty()) {
            append_disabled(
                &menu,
                "tray-account-token",
                &format!("   Token: {life}"),
                Some("refresh"),
            );
        }
    } else {
        append_disabled(
            &menu,
            "tray-account-empty",
            &t_fmt("app.trayNoActiveAccount", &[("total", &snap.total.to_string())]),
            Some("account"),
        );
    }

    let _ = menu.append(&PredefinedMenuItem::separator());
    append_action(
        &menu,
        "tray-refresh",
        &t("app.trayRefresh"),
        "refresh",
        email.is_some(),
    );
    append_action(
        &menu,
        "tray-switch",
        &t_fmt("app.traySwitchNext", &[("count", &snap.switchable.to_string())]),
        "switch",
        snap.switchable > 0,
    );
    append_action(
        &menu,
        "tray-copy",
        &t("app.trayCopyEmail"),
        "copy",
        email.is_some(),
    );
    let _ = menu.append(&PredefinedMenuItem::separator());
    append_action(&menu, "tray-show", &t("app.trayShowWindow"), "window", true);
    append_action(&menu, "tray-quit", &t("app.trayQuit"), "quit", true);

    menu
}

fn tooltip_for(snap: &TraySnapshot) -> String {
    match snap.email.as_deref().filter(|s| !s.is_empty()) {
        Some(email) => format!("Kiro Manager Lite · {email}"),
        None => t("app.trayTooltipSignedOut"),
    }
}

/// 由全局 `MenuEvent` 统一转发过来的托盘菜单动作
pub fn handle_tray_menu_event(id: &str) -> bool {
    match id {
        "tray-refresh" => {
            show_and_focus_main_window();
            emit(AppEvent::ShowMainWindow);
            emit(AppEvent::TrayAction("refresh".to_string()));
            true
        }
        "tray-switch" => {
            show_and_focus_main_window();
            emit(AppEvent::ShowMainWindow);
            emit(AppEvent::TrayAction("switch-next".to_string()));
            true
        }
        "tray-copy" => {
            let email = snapshot_state().lock().unwrap().email.clone();
            if let Some(addr) = email.filter(|s| !s.is_empty()) {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    let _ = cb.set_text(addr);
                }
            }
            true
        }
        "tray-show" => {
            show_and_focus_main_window();
            emit(AppEvent::ShowMainWindow);
            true
        }
        "tray-quit" => {
            show_and_focus_main_window();
            emit(AppEvent::ShowMainWindow);
            emit(AppEvent::ConfirmQuit);
            true
        }
        _ => false,
    }
}

fn install_tray_icon_event_handler() {
    TrayIconEvent::set_event_handler(Some(|event| match event {
        TrayIconEvent::DoubleClick { .. } => {
            emit(AppEvent::ShowMainWindow);
        }
        #[cfg(not(target_os = "macos"))]
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } => {
            emit(AppEvent::ShowMainWindow);
        }
        _ => {}
    }));
}

fn create_tray_main_thread() {
    let already_exists = TRAY_HANDLE.with(|cell| cell.borrow().is_some());
    if already_exists {
        return;
    }

    ensure_menu_event_handler();
    install_tray_icon_event_handler();

    let snap = compute_tray_snapshot();
    *snapshot_state().lock().unwrap() = snap.clone();
    *last_snapshot_key().lock().unwrap() = snapshot_cache_key(&snap);

    let menu = build_menu(&snap);
    let mut builder = TrayIconBuilder::new()
        .with_id(TRAY_ID)
        .with_menu(Box::new(menu))
        .with_tooltip(tooltip_for(&snap))
        .with_menu_on_left_click(cfg!(target_os = "macos"));

    if let Some(icon) = tray_app_icon() {
        #[cfg(target_os = "macos")]
        {
            builder = builder.with_icon_templated(icon);
        }
        #[cfg(not(target_os = "macos"))]
        {
            builder = builder.with_icon(icon);
        }
    }

    match builder.build() {
        Ok(tray) => {
            TRAY_HANDLE.with(|cell| {
                *cell.borrow_mut() = Some(tray);
            });
            log("info", "[Tray] created");
        }
        Err(e) => log("error", &format!("[Tray] failed to create: {e}")),
    }
}

/// 必须在主线程调用（macOS 须在事件循环启动后）。动态开启/关闭托盘图标。
pub fn set_tray_enabled_main_thread(enabled: bool) {
    if enabled {
        create_tray_main_thread();
    } else {
        destroy_tray_main_thread();
    }
}

/// 在主线程刷新托盘菜单（仅当摘要或语言变化时才重建菜单）
pub fn refresh_tray_main_thread() {
    let has_tray = TRAY_HANDLE.with(|cell| cell.borrow().is_some());
    if !has_tray {
        return;
    }
    let snap = compute_tray_snapshot();
    let key = snapshot_cache_key(&snap);
    {
        let mut prev = last_snapshot_key().lock().unwrap();
        if *prev == key {
            return;
        }
        *prev = key;
    }
    *snapshot_state().lock().unwrap() = snap.clone();

    let menu = build_menu(&snap);
    let tip = tooltip_for(&snap);
    TRAY_HANDLE.with(|cell| {
        if let Some(tray) = cell.borrow().as_ref() {
            tray.set_menu(Some(Box::new(menu)));
            let _ = tray.set_tooltip(Some(&tip));
        }
    });
}

/// 强制按当前语言与最新快照重建托盘菜单（用于语言切换后）
pub fn rebuild_tray_main_thread() {
    let has_tray = TRAY_HANDLE.with(|cell| cell.borrow().is_some());
    if !has_tray {
        return;
    }
    let snap = compute_tray_snapshot();
    *last_snapshot_key().lock().unwrap() = snapshot_cache_key(&snap);
    *snapshot_state().lock().unwrap() = snap.clone();

    let menu = build_menu(&snap);
    let tip = tooltip_for(&snap);
    TRAY_HANDLE.with(|cell| {
        if let Some(tray) = cell.borrow().as_ref() {
            tray.set_menu(Some(Box::new(menu)));
            let _ = tray.set_tooltip(Some(&tip));
        }
    });
}

/// 显式推送快照并在主线程刷新托盘菜单
pub fn set_tray_snapshot_main_thread(snapshot: TraySnapshot) {
    let has_tray = TRAY_HANDLE.with(|cell| cell.borrow().is_some());
    if !has_tray {
        return;
    }
    *snapshot_state().lock().unwrap() = snapshot.clone();
    *last_snapshot_key().lock().unwrap() = snapshot_cache_key(&snapshot);
    let menu = build_menu(&snapshot);
    let tip = tooltip_for(&snapshot);
    TRAY_HANDLE.with(|cell| {
        if let Some(tray) = cell.borrow().as_ref() {
            tray.set_menu(Some(Box::new(menu)));
            let _ = tray.set_tooltip(Some(&tip));
        }
    });
}

/// 在主线程销毁托盘图标
pub fn destroy_tray_main_thread() {
    TRAY_HANDLE.with(|cell| {
        if let Some(tray) = cell.borrow_mut().take() {
            let _ = tray.set_visible(false);
        }
    });
}

pub fn has_tray_main_thread() -> bool {
    TRAY_HANDLE.with(|cell| cell.borrow().is_some())
}

#[derive(Debug, Default, Clone)]
pub struct TrayWakePayload {
    pub navigate: Option<String>,
    pub tray_action: Option<String>,
    pub confirm_quit: bool,
    pub confirm_close: bool,
}

/// 在主窗口与渲染上下文完全销毁后的零 GPU 托盘常驻循环
pub fn wait_in_tray_until_show_or_quit(requeue_events: bool) -> TrayWakePayload {
    let entered_at = std::time::Instant::now();
    let mut post_hide_trimmed = false;
    let mut last_trim = std::time::Instant::now();

    while !crate::IS_QUITTING.load(std::sync::atomic::Ordering::SeqCst) {
        #[cfg(target_os = "macos")]
        {
            use objc2::rc::autoreleasepool;
            use objc2::MainThreadMarker;
            use objc2_app_kit::{NSApplication, NSEventMask};
            use objc2_foundation::{NSDate, NSDefaultRunLoopMode};

            if let Some(mtm) = MainThreadMarker::new() {
                autoreleasepool(|_| {
                    let app = NSApplication::sharedApplication(mtm);
                    let until = NSDate::dateWithTimeIntervalSinceNow(0.15);
                    if let Some(ev) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
                        NSEventMask::Any,
                        Some(&until),
                        unsafe { NSDefaultRunLoopMode },
                        true,
                    ) {
                        app.sendEvent(&ev);
                        app.updateWindows();
                    }
                });
            } else {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }

        let events = crate::events::drain();
        let mut tray_dirty = false;
        let mut should_reopen = false;
        let mut deferred = Vec::new();
        let mut wake = TrayWakePayload::default();
        for ev in events {
            match &ev {
                AppEvent::AccountsChanged | AppEvent::LanguageChanged(_) => {
                    tray_dirty = true;
                }
                AppEvent::ShowMainWindow => {
                    should_reopen = true;
                }
                AppEvent::Navigate(r) => {
                    wake.navigate = Some(r.clone());
                    should_reopen = true;
                    deferred.push(ev);
                }
                AppEvent::ConfirmQuit => {
                    wake.confirm_quit = true;
                    should_reopen = true;
                    deferred.push(ev);
                }
                AppEvent::ConfirmClose => {
                    wake.confirm_close = true;
                    should_reopen = true;
                    deferred.push(ev);
                }
                AppEvent::TrayAction(a) => {
                    wake.tray_action = Some(a.clone());
                    should_reopen = true;
                    deferred.push(ev);
                }
                AppEvent::SocialCallback(_) => {
                    should_reopen = true;
                    deferred.push(ev);
                }
                _ => {}
            }
        }
        if tray_dirty {
            refresh_tray_main_thread();
        }
        if should_reopen {
            if requeue_events && !deferred.is_empty() {
                crate::events::requeue(deferred);
            }
            return wake;
        }

        if !post_hide_trimmed && entered_at.elapsed() >= std::time::Duration::from_millis(1500) {
            post_hide_trimmed = true;
            crate::memory::trim_idle_memory();
        }
        if last_trim.elapsed() >= std::time::Duration::from_secs(60) {
            last_trim = std::time::Instant::now();
            crate::memory::trim_idle_memory();
        }
    }

    TrayWakePayload::default()
}
