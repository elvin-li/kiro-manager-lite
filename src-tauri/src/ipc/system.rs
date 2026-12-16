use crate::accounts::online_login::{cancel_login, shutdown_login_servers};
use crate::accounts::proactive_renewal::{
    clear_proactive_renewal, schedule_for_active_account,
};
use crate::backup::scheduler::{
    backup_status as get_backup_status_inner, clear_backup_state, run_backup_now,
    stop_backup_scheduler, on_backup_settings_changed,
};
use crate::backup::{
    apply_backup, build_backup, clear_renderer_storage, parse_backup, summarize_backup,
    wipe_local_data, DataFile,
};
use crate::desktop::appearance::apply_theme_mode;
use crate::desktop::browser::{is_http_url, open_url};
use crate::desktop::portal::{
    close_portal_windows, portal_bar_action as handle_portal_bar_action,
    portal_bar_ready as handle_portal_bar_ready, set_in_app_locale,
};
use crate::desktop::protocol::unregister_kiro_protocol;
use crate::desktop::tray::{destroy_tray, set_tray_enabled, set_tray_snapshot};
use crate::export::{export_to_file, export_to_xlsx, export_to_zip, reveal_exported};
use crate::gateway::{
    disable_gateway, set_gateway_retry_policy, shutdown_key_service_sync,
};
use crate::ipc::proxy::current_client_info;
use crate::kiro::api::set_usage_api_type;
use crate::kiro::cli_env::{kiro_cli_env_written, remove_kiro_cli_env};
use crate::kiro::endpoints::set_kiro_versions;
use crate::kiro::machine_id::{get_machine_id_status, restore_machine_id};
use crate::kiro::permissions::disable_shell_auto_approve;
use crate::logging::{clear_logs, export_logs, get_log_dir, log, query_logs, shutdown_logger_sync};
use crate::net::set_proxy_config;
use crate::proxy::clients::restore_proxy_client;
use crate::proxy::shutdown_proxy_sync;
use crate::store::{
    ensure_backup_dir, flush_store, get_backup_dir, get_data_dir, get_key_data, get_settings,
    get_shell_approve_backup, get_store_path, proxy_client_backup_targets, set_settings,
};
use crate::types::{
    ok_empty, AppInfo, AppSettings, BackupScheduleStatus, DataBackupSummary, ExportBundle,
    IpcEmpty, IpcResult, LogQuery, LogQueryResult, TraySnapshot, UpdateCheckResult,
    UpdateProgress, XlsxSheet,
};
use crate::updater::installer::{
    cancel_update, download_update, get_update_progress, install_update,
};
use crate::updater::check_for_update;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::{AppHandle, Manager};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

static PENDING_IMPORT: Mutex<Option<DataFile>> = Mutex::new(None);
pub static IS_QUITTING: AtomicBool = AtomicBool::new(false);

pub fn apply_runtime_settings(app: &AppHandle, settings: &AppSettings) {
    apply_theme_mode(app, &settings.theme_mode);
    set_usage_api_type(&settings.usage_api_type);
    set_proxy_config(settings.proxy_enabled, &settings.proxy_url);
    set_in_app_locale(Some(&settings.portal_locale));
    set_kiro_versions(
        Some(&settings.kiro_ide_version),
        Some(&settings.aws_sdk_version),
    );
    set_gateway_retry_policy(
        settings.gateway_auto_retry_throttle,
        &settings.gateway_retry_statuses,
        settings.gateway_retry_max_attempts,
        settings.gateway_retry_delay_ms,
    );
}

pub fn platform_node_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else {
        "linux"
    }
}

fn stop_services_for_relaunch() {
    stop_backup_scheduler();
    cancel_login();
    shutdown_login_servers();
    unregister_kiro_protocol();
    clear_proactive_renewal(Some("data reset"));
    shutdown_key_service_sync();
    shutdown_proxy_sync();
}

fn relaunch_now(app: &AppHandle) -> ! {
    IS_QUITTING.store(true, Ordering::SeqCst);
    flush_store();
    shutdown_logger_sync();
    app.restart();
}

pub fn graceful_quit(app: &AppHandle) {
    IS_QUITTING.store(true, Ordering::SeqCst);
    close_portal_windows(app);
    destroy_tray(app);
    app.exit(0);
}

#[tauri::command]
pub async fn file_export(
    app: AppHandle,
    content: String,
    filename: String,
) -> IpcResult<Value> {
    match export_to_file(&app, &content, &filename).await {
        Ok(val) => IpcResult::ok(val),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn file_export_xlsx(
    app: AppHandle,
    sheet: XlsxSheet,
    filename: String,
) -> IpcResult<Value> {
    match export_to_xlsx(&app, &sheet, &filename).await {
        Ok(val) => IpcResult::ok(val),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn file_export_zip(
    app: AppHandle,
    bundle: ExportBundle,
    filename: String,
) -> IpcResult<Value> {
    match export_to_zip(&app, &bundle, &filename).await {
        Ok(val) => IpcResult::ok(val),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn clipboard_write(app: AppHandle, text: String) -> IpcEmpty {
    match app.clipboard().write_text(text) {
        Ok(()) => ok_empty(),
        Err(e) => IpcResult::err(e.to_string()),
    }
}

#[tauri::command]
pub fn clipboard_read(app: AppHandle) -> IpcResult<String> {
    match app.clipboard().read_text() {
        Ok(text) => IpcResult::ok(text),
        Err(e) => IpcResult::err(e.to_string()),
    }
}

#[tauri::command]
pub fn settings_get(app: AppHandle) -> IpcResult<AppSettings> {
    let settings = get_settings();
    apply_runtime_settings(&app, &settings);
    IpcResult::ok(settings)
}

#[tauri::command]
pub fn settings_save(app: AppHandle, patch: Value) -> IpcResult<AppSettings> {
    let tray_changed = patch.get("trayEnabled").and_then(|v| v.as_bool());
    let proactive_changed = patch.get("proactiveRenewalEnabled").and_then(|v| v.as_bool());
    let backup_changed =
        patch.get("backupEnabled").is_some() || patch.get("backupCycle").is_some();

    let merged = set_settings(patch);
    apply_runtime_settings(&app, &merged);

    if let Some(enabled) = tray_changed {
        set_tray_enabled(&app, enabled);
    }
    if let Some(enabled) = proactive_changed {
        if enabled {
            schedule_for_active_account();
        } else {
            clear_proactive_renewal(Some("disabled by user"));
        }
    }
    if backup_changed {
        on_backup_settings_changed();
    }
    IpcResult::ok(merged)
}

#[tauri::command]
pub fn app_info(app: AppHandle) -> IpcResult<AppInfo> {
    let version = app.package_info().version.to_string();
    IpcResult::ok(AppInfo {
        version,
        electron: "Tauri v2 (Rust)".to_string(),
        chrome: "System WebView".to_string(),
        node: "None (Pure Rust)".to_string(),
        platform: platform_node_name().to_string(),
        store_path: get_store_path().to_string_lossy().into_owned(),
        data_dir: get_data_dir().to_string_lossy().into_owned(),
        backup_dir: get_backup_dir().to_string_lossy().into_owned(),
    })
}

#[tauri::command]
pub async fn app_check_update() -> IpcResult<UpdateCheckResult> {
    match check_for_update().await {
        Ok(res) => IpcResult::ok(res),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn app_update_progress() -> IpcResult<UpdateProgress> {
    IpcResult::ok(get_update_progress())
}

#[tauri::command]
pub async fn app_update_download(app: AppHandle, version: String) -> IpcResult<UpdateProgress> {
    match download_update(&app, &version).await {
        Ok(p) => IpcResult::ok(p),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn app_update_cancel() -> IpcResult<UpdateProgress> {
    match cancel_update().await {
        Ok(p) => IpcResult::ok(p),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn app_update_install(app: AppHandle) -> IpcResult<Value> {
    match install_update(&app).await {
        Ok(v) => IpcResult::ok(v),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn app_open_external(
    app: AppHandle,
    url: String,
    private_mode: Option<bool>,
) -> IpcResult<crate::types::BrowserOpenInfo> {
    if !is_http_url(&url) {
        return IpcResult::err("仅支持 http/https 链接");
    }
    match open_url(&app, &url, private_mode).await {
        Ok(info) => IpcResult::ok(info),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn app_show_path(app: AppHandle, target: String) -> IpcEmpty {
    let dir = match target.as_str() {
        "backup" => ensure_backup_dir(),
        "logs" => get_log_dir(),
        _ => get_data_dir(),
    };
    let _ = app.opener().open_path(dir.to_string_lossy(), None::<&str>);
    ok_empty()
}

#[tauri::command]
pub async fn backup_status() -> IpcResult<BackupScheduleStatus> {
    IpcResult::ok(get_backup_status_inner().await)
}

#[tauri::command]
pub async fn backup_run() -> IpcResult<BackupScheduleStatus> {
    IpcResult::ok(run_backup_now().await)
}

#[tauri::command]
pub async fn data_export(app: AppHandle) -> IpcResult<Value> {
    let stamp = chrono::Utc::now()
        .format("%Y%m%d-%H%M%S")
        .to_string();
    let default_name = format!("kiro-manager-lite-{stamp}.json");
    let mut builder = app
        .dialog()
        .file()
        .set_title("导出数据")
        .set_file_name(&default_name)
        .add_filter("Kiro Manager Lite 数据", &["json"]);
    if let Some(downloads) = dirs::download_dir() {
        builder = builder.set_directory(downloads);
    }
    if let Some(win) = app.get_webview_window("main") {
        builder = builder.set_parent(&win);
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    builder.save_file(move |picked| {
        let _ = tx.send(picked);
    });
    let Ok(Some(fp)) = rx.await else {
        return IpcResult::ok(json!({ "saved": false }));
    };
    let Ok(mut path) = fp.into_path() else {
        return IpcResult::ok(json!({ "saved": false }));
    };
    if path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
        != Some("json")
    {
        let mut s = path.to_string_lossy().into_owned();
        s.push_str(".json");
        path = std::path::PathBuf::from(s);
    }

    let content = build_backup();
    if let Err(e) = tokio::fs::write(&path, content.as_bytes()).await {
        return IpcResult::err(e.to_string());
    }
    reveal_exported(&app, &path);
    log("info", &format!("[Backup] 已导出数据：{}", path.display()));
    IpcResult::ok(json!({ "saved": true, "path": path.to_string_lossy() }))
}

#[tauri::command]
pub async fn data_import_pick(app: AppHandle) -> IpcResult<Option<DataBackupSummary>> {
    let mut builder = app
        .dialog()
        .file()
        .set_title("导入数据")
        .add_filter("Kiro Manager Lite 数据", &["json"]);
    if let Some(win) = app.get_webview_window("main") {
        builder = builder.set_parent(&win);
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    builder.pick_file(move |picked| {
        let _ = tx.send(picked);
    });
    let Ok(Some(fp)) = rx.await else {
        return IpcResult::ok(None);
    };
    let Ok(path) = fp.into_path() else {
        return IpcResult::ok(None);
    };
    if path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
        != Some("json")
    {
        return IpcResult::err("只支持导入 .json 数据文件");
    }

    let text = match tokio::fs::read_to_string(&path).await {
        Ok(t) => t,
        Err(e) => return IpcResult::err(e.to_string()),
    };
    let parsed = match parse_backup(&text) {
        Ok(p) => p,
        Err(e) => return IpcResult::err(e),
    };
    let summary = summarize_backup(&parsed)
        .into_data_backup_summary(path.to_string_lossy().into_owned());
    *PENDING_IMPORT.lock().unwrap() = Some(parsed);
    IpcResult::ok(Some(summary))
}

#[tauri::command]
pub fn data_import_apply(app: AppHandle) -> IpcEmpty {
    let pending = PENDING_IMPORT.lock().unwrap().take();
    let Some(file) = pending else {
        return IpcResult::err("请先选择要导入的备份文件");
    };
    log("info", "[Backup] 导入数据，应用将重启");
    stop_services_for_relaunch();
    if let Err(e) = apply_backup(&file) {
        return IpcResult::err(e);
    }
    relaunch_now(&app);
}

#[tauri::command]
pub async fn data_reset(app: AppHandle) -> IpcEmpty {
    log("info", "[Backup] 清除全部数据，应用将重启");
    let machine_changed = {
        let status = get_machine_id_status().await;
        status.backup.is_some() && !status.matches_backup
    };
    if machine_changed {
        match restore_machine_id().await {
            Ok(r) => {
                for w in r.warnings {
                    log("warn", &format!("[Backup] 还原机器码：{w}"));
                }
            }
            Err(e) => log("warn", &format!("[Backup] 还原机器码失败：{e}")),
        }
    }
    if get_key_data().enabled {
        if let Err(e) = disable_gateway().await {
            log("warn", &format!("[Backup] 还原 Kiro IDE 端点失败：{e}"));
        }
    }
    if get_shell_approve_backup().is_some() {
        if let Err(e) = disable_shell_auto_approve().await {
            log("warn", &format!("[Backup] 还原 Shell 自动同意失败：{e}"));
        }
    }
    let info = current_client_info();
    let noop = |_: &str| {};
    for target in proxy_client_backup_targets() {
        if let Err(e) = restore_proxy_client(&target, &info, &noop).await {
            log("warn", &format!("[Backup] 还原 {target} 配置失败：{e}"));
        }
    }
    if kiro_cli_env_written() || !cfg!(target_os = "windows") {
        if let Err(e) = remove_kiro_cli_env().await {
            log("warn", &format!("[Backup] 移除 KIRO_API_KEY 失败：{e}"));
        }
    }
    clear_logs().await;
    clear_renderer_storage(&app).await;
    stop_services_for_relaunch();
    wipe_local_data();
    clear_backup_state();
    relaunch_now(&app);
}

#[tauri::command]
pub fn log_query(query: Option<LogQuery>) -> IpcResult<LogQueryResult> {
    IpcResult::ok(query_logs(query))
}

#[tauri::command]
pub async fn log_clear() -> IpcEmpty {
    clear_logs().await;
    ok_empty()
}

#[tauri::command]
pub fn log_export(query: Option<LogQuery>) -> IpcResult<Value> {
    IpcResult::ok(json!({ "content": export_logs(query) }))
}

#[tauri::command]
pub fn tray_sync(app: AppHandle, snapshot: TraySnapshot) -> IpcEmpty {
    set_tray_snapshot(&app, snapshot);
    ok_empty()
}

#[tauri::command]
pub fn app_quit(app: AppHandle) -> IpcEmpty {
    graceful_quit(&app);
    ok_empty()
}

#[tauri::command]
pub fn app_close_choice(app: AppHandle, choice: String) -> IpcEmpty {
    match choice.as_str() {
        "minimize" => {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.hide();
            }
            #[cfg(target_os = "macos")]
            {
                let _ = app.set_dock_visibility(false);
            }
        }
        "quit" => {
            graceful_quit(&app);
        }
        _ => {}
    }
    ok_empty()
}

#[tauri::command]
pub fn portal_bar_action(
    app: AppHandle,
    window_label: String,
    name: String,
    payload: Option<String>,
) {
    handle_portal_bar_action(&app, &window_label, &name, payload.as_deref());
}

#[tauri::command]
pub fn portal_bar_ready(app: AppHandle, window_label: String) {
    handle_portal_bar_ready(&app, &window_label);
}
