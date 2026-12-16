use crate::ipc::accounts::reveal_or_open_dir;
use crate::kiro::cli_env::{
    kiro_cli_env_status as fetch_kiro_cli_env_status, remove_kiro_cli_env, write_kiro_cli_env,
};
use crate::logging::log;
use crate::proxy::clients::install::{
    clear_custom_path, pick_dialog_options, reset_install_cache, save_custom_path,
};
use crate::proxy::clients::{
    apply_proxy_client, display_files, open_proxy_client,
    proxy_client_states as fetch_proxy_client_states, restore_proxy_client,
    sync_codex_catalog_file, ClientApplyInfo,
};
use crate::proxy::{
    apply_proxy_config, clear_proxy_logs, clear_proxy_usage, create_proxy_key, delete_proxy_key,
    generate_proxy_key, list_proxy_keys, proxy_key_usage as get_proxy_key_usage, proxy_logs,
    proxy_models, proxy_status, proxy_usage, refresh_proxy_models, reset_proxy_key_usage,
    reset_proxy_stats, set_default_proxy_key, start_proxy, stop_proxy, try_proxy_endpoint,
    update_proxy_key, ProxyTryInput, ProxyTryResult,
};
use crate::store::{get_proxy_config, save_proxy_config};
use crate::types::{
    ok_empty, IpcEmpty, IpcResult, KiroCliEnvStatus, KiroModelInfo, ProxyApiKeyView,
    ProxyClientState, ProxyKeyUsage, ProxyModelCache, ProxyStatus, FALLBACK_MODEL_IDS,
};
use serde_json::{json, Value};
use std::path::Path;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::DialogExt;

pub(crate) fn current_client_info() -> ClientApplyInfo {
    let cfg = get_proxy_config();
    let models = proxy_models().map(|m| m.models).unwrap_or_else(|| {
        FALLBACK_MODEL_IDS
            .iter()
            .map(|id| KiroModelInfo {
                model_id: (*id).to_string(),
                ..Default::default()
            })
            .collect()
    });
    ClientApplyInfo {
        base_url: format!("http://127.0.0.1:{}", cfg.port),
        api_key: cfg.api_key,
        model: cfg.default_model,
        effort: cfg.default_effort,
        models,
    }
}

#[tauri::command]
pub fn proxy_state() -> IpcResult<Value> {
    IpcResult::ok(json!({
        "config": get_proxy_config(),
        "status": proxy_status(),
        "logs": proxy_logs(),
        "usage": proxy_usage(),
        "models": proxy_models(),
    }))
}

#[tauri::command]
pub async fn proxy_save_config(patch: Value) -> IpcResult<Value> {
    let merged = save_proxy_config(patch);
    match apply_proxy_config(merged.clone()).await {
        Ok(status) => IpcResult::ok(json!({ "config": merged, "status": status })),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn proxy_start() -> IpcResult<ProxyStatus> {
    match start_proxy().await {
        Ok(s) => IpcResult::ok(s),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn proxy_stop() -> IpcResult<ProxyStatus> {
    IpcResult::ok(stop_proxy())
}

#[tauri::command]
pub fn proxy_clear_logs() -> IpcEmpty {
    clear_proxy_logs();
    ok_empty()
}

#[tauri::command]
pub fn proxy_reset_stats() -> IpcResult<ProxyStatus> {
    let status = reset_proxy_stats();
    clear_proxy_usage();
    IpcResult::ok(status)
}

#[tauri::command]
pub async fn proxy_try_endpoint(input: ProxyTryInput) -> IpcResult<ProxyTryResult> {
    match try_proxy_endpoint(input).await {
        Ok(res) => IpcResult::ok(res),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn proxy_keys() -> IpcResult<Vec<ProxyApiKeyView>> {
    IpcResult::ok(list_proxy_keys())
}

#[tauri::command]
pub fn proxy_key_create(input: Option<Value>) -> IpcResult<ProxyApiKeyView> {
    let val = input.unwrap_or(Value::Null);
    let name = val
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let credit_limit = val.get("creditLimit").and_then(|v| v.as_f64());
    IpcResult::ok(create_proxy_key(name, credit_limit))
}

#[tauri::command]
pub fn proxy_key_update(id: String, patch: Option<Value>) -> IpcResult<Vec<ProxyApiKeyView>> {
    let val = patch.unwrap_or(Value::Null);
    let name = val
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let credit_limit = val.get("creditLimit").and_then(|v| v.as_f64());
    let enabled = val.get("enabled").and_then(|v| v.as_bool());
    match update_proxy_key(&id, name, credit_limit, enabled) {
        Ok(()) => IpcResult::ok(list_proxy_keys()),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn proxy_key_delete(id: String) -> IpcResult<Vec<ProxyApiKeyView>> {
    match delete_proxy_key(&id) {
        Ok(()) => IpcResult::ok(list_proxy_keys()),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn proxy_key_set_default(id: String) -> IpcResult<Value> {
    if let Err(e) = set_default_proxy_key(&id) {
        return IpcResult::err(e);
    }
    let config = get_proxy_config();
    match apply_proxy_config(config.clone()).await {
        Ok(status) => IpcResult::ok(json!({
            "keys": list_proxy_keys(),
            "config": config,
            "status": status
        })),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn proxy_key_usage(id: String) -> IpcResult<ProxyKeyUsage> {
    IpcResult::ok(get_proxy_key_usage(&id))
}

#[tauri::command]
pub fn proxy_key_reset_usage(id: String) -> IpcResult<Vec<ProxyApiKeyView>> {
    reset_proxy_key_usage(&id);
    IpcResult::ok(list_proxy_keys())
}

#[tauri::command]
pub async fn proxy_regenerate_default_key() -> IpcResult<Value> {
    let merged = save_proxy_config(json!({ "apiKey": generate_proxy_key() }));
    match apply_proxy_config(merged.clone()).await {
        Ok(status) => IpcResult::ok(json!({ "config": merged, "status": status })),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn proxy_refresh_models() -> IpcResult<ProxyModelCache> {
    match refresh_proxy_models().await {
        Ok(cache) => {
            let cfg = get_proxy_config();
            sync_codex_catalog_file(&cache.models, &cfg.default_model, &cfg.default_effort).await;
            IpcResult::ok(cache)
        }
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn proxy_client_states(fresh: Option<bool>) -> IpcResult<Vec<ProxyClientState>> {
    if fresh.unwrap_or(false) {
        reset_install_cache();
    }
    let info = current_client_info();
    IpcResult::ok(fetch_proxy_client_states(&info).await)
}

#[tauri::command]
pub async fn proxy_client_apply(
    app: AppHandle,
    target: String,
) -> IpcResult<Vec<ProxyClientState>> {
    let info = current_client_info();
    let app_prog = app.clone();
    let target_prog = target.clone();
    let progress = move |line: &str| {
        log("info", &format!("[Proxy] {target_prog} 写入：{line}"));
        let _ = app_prog.emit(
            "proxy:client-progress",
            json!({ "target": target_prog, "line": line }),
        );
    };
    match apply_proxy_client(&target, &info, &progress).await {
        Ok(states) => IpcResult::ok(states),
        Err(e) => {
            log("error", &format!("[Proxy] {target} 配置写入失败：{e}"));
            IpcResult::err(e)
        }
    }
}

#[tauri::command]
pub async fn proxy_client_restore(
    app: AppHandle,
    target: String,
) -> IpcResult<Vec<ProxyClientState>> {
    let info = current_client_info();
    let app_prog = app.clone();
    let target_prog = target.clone();
    let progress = move |line: &str| {
        log("info", &format!("[Proxy] {target_prog} 还原：{line}"));
        let _ = app_prog.emit(
            "proxy:client-progress",
            json!({ "target": target_prog, "line": line }),
        );
    };
    match restore_proxy_client(&target, &info, &progress).await {
        Ok(states) => IpcResult::ok(states),
        Err(e) => {
            log("error", &format!("[Proxy] {target} 配置还原失败：{e}"));
            IpcResult::err(e)
        }
    }
}

#[tauri::command]
pub async fn proxy_client_open(target: String) -> IpcEmpty {
    match open_proxy_client(&target).await {
        Ok(()) => ok_empty(),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn proxy_client_pick_path(
    app: AppHandle,
    target: String,
) -> IpcResult<Option<Vec<ProxyClientState>>> {
    let spec = pick_dialog_options(&target);
    let mut builder = app.dialog().file().set_title(&spec.title);
    if let Some(ref def_path) = spec.default_path {
        builder = builder.set_directory(def_path);
    }
    for (name, exts) in &spec.filters {
        let ext_refs: Vec<&str> = exts.iter().map(String::as_str).collect();
        builder = builder.add_filter(name, &ext_refs);
    }
    if let Some(win) = app.get_webview_window("main") {
        builder = builder.set_parent(&win);
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    if spec.directory {
        builder.pick_folder(move |picked| {
            let _ = tx.send(picked);
        });
    } else {
        builder.pick_file(move |picked| {
            let _ = tx.send(picked);
        });
    }

    let Ok(picked_opt) = rx.await else {
        return IpcResult::ok(None);
    };
    let Some(fp) = picked_opt else {
        return IpcResult::ok(None);
    };
    let Ok(path) = fp.into_path() else {
        return IpcResult::ok(None);
    };

    if let Err(e) = save_custom_path(&target, &path.to_string_lossy()).await {
        return IpcResult::err(e);
    }
    let info = current_client_info();
    IpcResult::ok(Some(fetch_proxy_client_states(&info).await))
}

#[tauri::command]
pub async fn proxy_client_clear_path(target: String) -> IpcResult<Vec<ProxyClientState>> {
    clear_custom_path(&target);
    let info = current_client_info();
    IpcResult::ok(fetch_proxy_client_states(&info).await)
}

#[tauri::command]
pub fn proxy_client_reveal(app: AppHandle, target: String, index: usize) -> IpcEmpty {
    let files = display_files(&target);
    let Some(file) = files.get(index) else {
        return IpcResult::err("未知的配置文件");
    };
    reveal_or_open_dir(&app, Path::new(file));
    ok_empty()
}

#[tauri::command]
pub async fn kiro_cli_env_status() -> IpcResult<KiroCliEnvStatus> {
    IpcResult::ok(fetch_kiro_cli_env_status().await)
}

#[tauri::command]
pub async fn kiro_cli_env_write(key: String) -> IpcResult<KiroCliEnvStatus> {
    match write_kiro_cli_env(&key).await {
        Ok(s) => IpcResult::ok(s),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn kiro_cli_env_remove() -> IpcResult<KiroCliEnvStatus> {
    match remove_kiro_cli_env().await {
        Ok(s) => IpcResult::ok(s),
        Err(e) => IpcResult::err(e),
    }
}
