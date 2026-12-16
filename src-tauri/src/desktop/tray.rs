// 系统托盘（macOS 菜单栏 / Windows & Linux 通知区）：展示当前账号信息，提供刷新 / 切号 / 显示窗口 / 退出
use crate::logging::log;
use crate::types::TraySnapshot;
use image::imageops::FilterType;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tauri::image::Image;
use tauri::menu::{IconMenuItemBuilder, Menu, MenuItemBuilder, PredefinedMenuItem};
#[cfg(not(target_os = "macos"))]
use tauri::tray::{MouseButton, MouseButtonState};
use tauri::tray::{TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_clipboard_manager::ClipboardExt;

const TRAY_ID: &str = "kiro-tray";

static ICON_ACCOUNT: &[u8] = include_bytes!("../../../resources/tray/account.png");
static ICON_APP: &[u8] = include_bytes!("../../../resources/tray/app.png");
static ICON_COPY: &[u8] = include_bytes!("../../../resources/tray/copy.png");
static ICON_OFFLINE: &[u8] = include_bytes!("../../../resources/tray/offline.png");
static ICON_OK: &[u8] = include_bytes!("../../../resources/tray/ok.png");
static ICON_ONLINE: &[u8] = include_bytes!("../../../resources/tray/online.png");
static ICON_QUIT: &[u8] = include_bytes!("../../../resources/tray/quit.png");
static ICON_REFRESH: &[u8] = include_bytes!("../../../resources/tray/refresh.png");
static ICON_SWITCH: &[u8] = include_bytes!("../../../resources/tray/switch.png");
static ICON_USAGE: &[u8] = include_bytes!("../../../resources/tray/usage.png");
static ICON_WARNING: &[u8] = include_bytes!("../../../resources/tray/warning.png");
static ICON_WINDOW: &[u8] = include_bytes!("../../../resources/tray/window.png");

static SNAPSHOT: OnceLock<Mutex<TraySnapshot>> = OnceLock::new();
static ICON_CACHE: OnceLock<Mutex<HashMap<String, Image<'static>>>> = OnceLock::new();

fn snapshot_state() -> &'static Mutex<TraySnapshot> {
    SNAPSHOT.get_or_init(|| Mutex::new(TraySnapshot::default()))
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

fn load_resized_icon(name: &str, size: u32) -> Option<Image<'static>> {
    let key = format!("{name}@{size}");
    let cache = ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(cached) = cache.lock().unwrap().get(&key) {
        return Some(cached.clone());
    }
    let decoded = image::load_from_memory(raw_icon_bytes(name)).ok()?;
    let resized = decoded.resize_exact(size, size, FilterType::Lanczos3);
    let rgba = resized.into_rgba8().into_raw();
    let img = Image::new_owned(rgba, size, size);
    cache.lock().unwrap().insert(key, img.clone());
    Some(img)
}

fn menu_icon(name: &str) -> Option<Image<'static>> {
    let size = if cfg!(target_os = "macos") { 32 } else { 16 };
    load_resized_icon(name, size)
}

fn tray_app_icon() -> Option<Image<'static>> {
    let size = if cfg!(target_os = "macos") { 36 } else { 32 };
    load_resized_icon("app", size)
}

fn format_credit(v: f64) -> String {
    if (v.fract()).abs() < 1e-6 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// 把主窗口带到前台（包括从 macOS Dock 隐藏态恢复）
pub fn focus_main_window<R: Runtime>(app: &AppHandle<R>) {
    #[cfg(target_os = "macos")]
    {
        let _ = app.set_dock_visibility(true);
    }
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

fn append_disabled<R: Runtime>(
    app: &AppHandle<R>,
    menu: &Menu<R>,
    id: &str,
    label: &str,
    icon_name: Option<&str>,
) -> tauri::Result<()> {
    if let Some(icon) = icon_name.and_then(menu_icon) {
        let item = IconMenuItemBuilder::with_id(id, label)
            .enabled(false)
            .icon(icon)
            .build(app)?;
        menu.append(&item)?;
    } else {
        let item = MenuItemBuilder::with_id(id, label)
            .enabled(false)
            .build(app)?;
        menu.append(&item)?;
    }
    Ok(())
}

fn append_action<R: Runtime>(
    app: &AppHandle<R>,
    menu: &Menu<R>,
    id: &str,
    label: &str,
    icon_name: &str,
    enabled: bool,
) -> tauri::Result<()> {
    if let Some(icon) = menu_icon(icon_name) {
        let item = IconMenuItemBuilder::with_id(id, label)
            .enabled(enabled)
            .icon(icon)
            .build(app)?;
        menu.append(&item)?;
    } else {
        let item = MenuItemBuilder::with_id(id, label)
            .enabled(enabled)
            .build(app)?;
        menu.append(&item)?;
    }
    Ok(())
}

fn build_menu<R: Runtime>(app: &AppHandle<R>, snap: &TraySnapshot) -> tauri::Result<Menu<R>> {
    let menu = Menu::new(app)?;
    let version = app.package_info().version.to_string();
    append_disabled(
        app,
        &menu,
        "tray-version",
        &format!("Kiro Manager Lite v{version}"),
        Some("app"),
    )?;
    menu.append(&PredefinedMenuItem::separator(app)?)?;

    let email = snap.email.as_deref().filter(|s| !s.is_empty());
    if let Some(addr) = email {
        append_disabled(
            app,
            &menu,
            "tray-login-status",
            &format!("已登录：{addr}"),
            Some("online"),
        )?;
    } else {
        append_disabled(
            app,
            &menu,
            "tray-login-status",
            "当前未登录 Kiro IDE",
            Some("offline"),
        )?;
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;

    if let Some(addr) = email {
        append_disabled(app, &menu, "tray-account-hdr", "当前账户", Some("account"))?;
        append_disabled(app, &menu, "tray-account-email", &format!("   {addr}"), None)?;
        let idp = snap.idp.as_deref().unwrap_or("未知");
        let sub = snap.subscription.as_deref().unwrap_or("未知");
        let status = snap.status.as_deref().unwrap_or("未知");
        let health_icon = if snap.healthy.unwrap_or(false) {
            "ok"
        } else {
            "warning"
        };
        append_disabled(
            app,
            &menu,
            "tray-account-info",
            &format!("   身份: {idp} | {sub} | {status}"),
            Some(health_icon),
        )?;
        if let Some(limit) = snap.usage_limit.filter(|&v| v > 0.0) {
            let cur = snap.usage_current.unwrap_or(0.0);
            append_disabled(
                app,
                &menu,
                "tray-account-usage",
                &format!(
                    "   用量: {} / {} Credits",
                    format_credit(cur),
                    format_credit(limit)
                ),
                Some("usage"),
            )?;
        }
        if let Some(days) = snap.days_remaining {
            append_disabled(
                app,
                &menu,
                "tray-account-sub",
                &format!("   订阅: 剩 {days} 天"),
                Some("usage"),
            )?;
        }
        if let Some(life) = snap.token_life.as_deref().filter(|s| !s.is_empty()) {
            append_disabled(
                app,
                &menu,
                "tray-account-token",
                &format!("   Token: {life}"),
                Some("refresh"),
            )?;
        }
    } else {
        append_disabled(
            app,
            &menu,
            "tray-account-empty",
            &format!("共 {} 个账号，去主窗口切换一个使用", snap.total),
            Some("account"),
        )?;
    }

    menu.append(&PredefinedMenuItem::separator(app)?)?;
    append_action(
        app,
        &menu,
        "tray-refresh",
        "刷新账户信息",
        "refresh",
        email.is_some(),
    )?;
    append_action(
        app,
        &menu,
        "tray-switch",
        &format!("切换到下一个账户 ({} 个可用)", snap.switchable),
        "switch",
        snap.switchable > 0,
    )?;
    append_action(
        app,
        &menu,
        "tray-copy",
        "复制当前邮箱",
        "copy",
        email.is_some(),
    )?;
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    append_action(app, &menu, "tray-show", "显示主窗口", "window", true)?;
    append_action(app, &menu, "tray-quit", "退出程序", "quit", true)?;

    Ok(menu)
}

fn tooltip_for(snap: &TraySnapshot) -> String {
    match snap.email.as_deref().filter(|s| !s.is_empty()) {
        Some(email) => format!("Kiro Manager Lite · {email}"),
        None => "Kiro Manager Lite · 未登录".to_string(),
    }
}

fn refresh_tray<R: Runtime>(app: &AppHandle<R>) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    let snap = snapshot_state().lock().unwrap().clone();
    if let Ok(menu) = build_menu(app, &snap) {
        let _ = tray.set_menu(Some(menu));
    }
    let _ = tray.set_tooltip(Some(tooltip_for(&snap)));
}

fn create_tray<R: Runtime>(app: &AppHandle<R>) {
    if app.tray_by_id(TRAY_ID).is_some() {
        return;
    }
    let snap = snapshot_state().lock().unwrap().clone();
    let Ok(menu) = build_menu(app, &snap) else {
        log("error", "[Tray] failed to build tray menu");
        return;
    };
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip(tooltip_for(&snap))
        .show_menu_on_left_click(cfg!(target_os = "macos"));

    if let Some(icon) = tray_app_icon() {
        #[cfg(target_os = "macos")]
        {
            builder = builder.icon_templated(icon);
        }
        #[cfg(not(target_os = "macos"))]
        {
            builder = builder.icon(icon);
        }
    }

    builder = builder
        .on_menu_event(|app_handle, event| match event.id().as_ref() {
            "tray-refresh" => {
                focus_main_window(app_handle);
                let _ = app_handle.emit("tray:action", "refresh");
            }
            "tray-switch" => {
                focus_main_window(app_handle);
                let _ = app_handle.emit("tray:action", "switch-next");
            }
            "tray-copy" => {
                let email = snapshot_state().lock().unwrap().email.clone();
                if let Some(addr) = email.filter(|s| !s.is_empty()) {
                    let _ = app_handle.clipboard().write_text(addr);
                }
            }
            "tray-show" => {
                focus_main_window(app_handle);
            }
            "tray-quit" => {
                focus_main_window(app_handle);
                let _ = app_handle.emit("app:confirm-quit", ());
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| match event {
            TrayIconEvent::DoubleClick { .. } => {
                focus_main_window(tray.app_handle());
            }
            #[cfg(not(target_os = "macos"))]
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } => {
                focus_main_window(tray.app_handle());
            }
            _ => {}
        });

    match builder.build(app) {
        Ok(_) => log("info", "[Tray] created"),
        Err(e) => log("error", &format!("[Tray] failed to create: {e}")),
    }
}

/// 初始化系统托盘
pub fn init_tray<R: Runtime>(app: &AppHandle<R>, enabled: bool) {
    set_tray_enabled(app, enabled);
}

/// 动态启用 / 关闭托盘图标
pub fn set_tray_enabled<R: Runtime>(app: &AppHandle<R>, enabled: bool) {
    if enabled {
        create_tray(app);
    } else {
        destroy_tray(app);
    }
}

/// 渲染进程推送账号摘要后刷新托盘菜单
pub fn set_tray_snapshot<R: Runtime>(app: &AppHandle<R>, snapshot: TraySnapshot) {
    *snapshot_state().lock().unwrap() = snapshot;
    refresh_tray(app);
}

/// 销毁托盘图标
pub fn destroy_tray<R: Runtime>(app: &AppHandle<R>) {
    if let Some(tray) = app.remove_tray_by_id(TRAY_ID) {
        let _ = tray.set_visible(false);
    }
}
