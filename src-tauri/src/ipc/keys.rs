use crate::gateway::{
    add_key, configure_gateway, delete_key, detect_kiro_capability, disable_gateway,
    enable_gateway, get_gateway_stats, get_gateway_status, get_points, import_keys,
    inspect_gateway_conflict, list_key_model_details, list_key_models, load_keys,
    record_chat_test_result, reset_gateway_stats, select_key, set_key_groups, set_keys_group,
    set_keys_note, set_keys_trashed, sync_key, sync_key_entry, update_key, update_key_region,
};
use crate::kiro::chat::stream_api_key_chat;
use crate::types::{
    AccountGroup, ApiKeyChatTestInput, ChatTestChunk, ChatTestResponse, ChatTestResult,
    GatewayCallPoint, GatewayPorts, IpcResult, KeyGatewayConflict, KeyGatewayData,
    KeyGatewayStatus, KeyGatewayUsageStats, KeyModelInfo, KiroCapability, KiroModelInfo,
};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, Emitter};
use tokio_util::sync::CancellationToken;

static KEY_CHAT_ABORTERS: OnceLock<Mutex<HashMap<String, CancellationToken>>> = OnceLock::new();

fn key_chat_aborters() -> &'static Mutex<HashMap<String, CancellationToken>> {
    KEY_CHAT_ABORTERS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[tauri::command]
pub fn keys_load() -> IpcResult<KeyGatewayData> {
    IpcResult::ok(load_keys())
}

#[tauri::command]
pub fn keys_add(
    key: String,
    note: Option<String>,
    region: Option<String>,
) -> IpcResult<KeyGatewayData> {
    match add_key(&key, note.as_deref(), region.as_deref()) {
        Ok(data) => IpcResult::ok(data),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn keys_import(text: String, region: Option<String>) -> IpcResult<Value> {
    let res = import_keys(&text, region.as_deref());
    IpcResult::ok(serde_json::to_value(res).unwrap_or(Value::Null))
}

#[tauri::command]
pub fn keys_update(id: String, note: String) -> IpcResult<KeyGatewayData> {
    match update_key(&id, &note) {
        Ok(data) => IpcResult::ok(data),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn keys_set_note(ids: Vec<String>, note: String) -> IpcResult<KeyGatewayData> {
    IpcResult::ok(set_keys_note(&ids, &note))
}

#[tauri::command]
pub fn keys_set_groups(groups: Vec<AccountGroup>) -> IpcResult<KeyGatewayData> {
    IpcResult::ok(set_key_groups(groups))
}

#[tauri::command]
pub fn keys_set_group(ids: Vec<String>, group_ids: Vec<String>) -> IpcResult<KeyGatewayData> {
    match set_keys_group(&ids, &group_ids) {
        Ok(data) => IpcResult::ok(data),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn keys_set_trashed(ids: Vec<String>, trashed: bool) -> IpcResult<KeyGatewayData> {
    match set_keys_trashed(&ids, trashed) {
        Ok(data) => IpcResult::ok(data),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn keys_set_region(id: String, region: String) -> IpcResult<Value> {
    match update_key_region(&id, &region).await {
        Ok(res) => IpcResult::ok(serde_json::to_value(res).unwrap_or(Value::Null)),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn keys_delete(id: String) -> IpcResult<KeyGatewayData> {
    match delete_key(&id) {
        Ok(data) => IpcResult::ok(data),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn keys_select(id: Option<String>) -> IpcResult<Value> {
    match select_key(id.as_deref().unwrap_or("")).await {
        Ok(res) => IpcResult::ok(serde_json::to_value(res).unwrap_or(Value::Null)),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn keys_models(id: String) -> IpcResult<Vec<KeyModelInfo>> {
    match list_key_models(&id).await {
        Ok(list) => IpcResult::ok(list),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn keys_model_details(id: String) -> IpcResult<Vec<KiroModelInfo>> {
    match list_key_model_details(&id).await {
        Ok(list) => IpcResult::ok(list),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn keys_sync(id: String) -> IpcResult<KeyGatewayData> {
    match sync_key(&id).await {
        Ok(data) => IpcResult::ok(data),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn keys_sync_entry(id: String) -> IpcResult<Value> {
    let res = sync_key_entry(&id).await;
    IpcResult::ok(serde_json::to_value(res).unwrap_or(Value::Null))
}

#[tauri::command]
pub async fn key_gateway_status() -> IpcResult<KeyGatewayStatus> {
    IpcResult::ok(get_gateway_status(None, false).await)
}

#[tauri::command]
pub async fn key_gateway_capability() -> IpcResult<KiroCapability> {
    IpcResult::ok(detect_kiro_capability(false).await)
}

#[tauri::command]
pub fn key_gateway_stats() -> IpcResult<HashMap<String, KeyGatewayUsageStats>> {
    IpcResult::ok(get_gateway_stats())
}

#[tauri::command]
pub fn key_gateway_stats_reset(
    key_id: Option<String>,
) -> IpcResult<HashMap<String, KeyGatewayUsageStats>> {
    reset_gateway_stats(key_id.as_deref());
    IpcResult::ok(get_gateway_stats())
}

#[tauri::command]
pub fn key_gateway_history(key_id: String) -> IpcResult<Vec<GatewayCallPoint>> {
    IpcResult::ok(get_points(&key_id))
}

#[tauri::command]
pub async fn key_gateway_inspect_conflict() -> IpcResult<Option<KeyGatewayConflict>> {
    IpcResult::ok(inspect_gateway_conflict().await)
}

#[tauri::command]
pub async fn key_gateway_enable(
    key_id: Option<String>,
    force: Option<bool>,
) -> IpcResult<KeyGatewayStatus> {
    match enable_gateway(key_id.as_deref(), force.unwrap_or(false)).await {
        Ok(status) => IpcResult::ok(status),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn key_gateway_disable() -> IpcResult<KeyGatewayStatus> {
    match disable_gateway().await {
        Ok(status) => IpcResult::ok(status),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn key_gateway_configure(input: Value) -> IpcResult<Value> {
    let ports: Option<GatewayPorts> = input
        .get("ports")
        .and_then(|p| serde_json::from_value(p.clone()).ok());
    match configure_gateway(ports).await {
        Ok(res) => IpcResult::ok(serde_json::to_value(res).unwrap_or(Value::Null)),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn keys_chat_test(
    app: AppHandle,
    request_id: String,
    input: ApiKeyChatTestInput,
) -> ChatTestResponse {
    let data = load_keys();
    let Some(entry) = data.keys.into_iter().find(|k| k.id == input.key_id) else {
        return ChatTestResponse {
            success: false,
            data: None,
            error: Some("未找到该 API Key".to_string()),
            raw: None,
        };
    };

    let token = CancellationToken::new();
    {
        let mut map = key_chat_aborters().lock().unwrap();
        map.insert(request_id.clone(), token.clone());
    }

    let req_id_chunk = request_id.clone();
    let app_chunk = app.clone();
    let res = stream_api_key_chat(
        &entry.key,
        &entry.region,
        &input.model_id,
        &input.message,
        input.additional_model_request_fields,
        move |delta| {
            let _ = app_chunk.emit(
                "keys:chat-chunk",
                ChatTestChunk {
                    request_id: req_id_chunk.clone(),
                    delta: delta.to_string(),
                },
            );
        },
        token.clone(),
    )
    .await;

    let was_cancelled = token.is_cancelled();
    {
        let mut map = key_chat_aborters().lock().unwrap();
        if map
            .get(&request_id)
            .map(|existing| existing.is_cancelled() == was_cancelled)
            .unwrap_or(false)
        {
            map.remove(&request_id);
        }
    }

    match res {
        Ok(r) => {
            record_chat_test_result(&entry.id, None);
            ChatTestResponse {
                success: true,
                data: Some(ChatTestResult {
                    endpoint: r.endpoint,
                    text: r.text,
                    raw: r.raw,
                    first_byte_ms: r.first_byte_ms,
                    total_ms: r.total_ms,
                    model_id: r.model_id,
                    thinking_chars: r.thinking_chars,
                }),
                error: None,
                raw: None,
            }
        }
        Err(err) => {
            if !was_cancelled {
                record_chat_test_result(&entry.id, Some(&err.message));
            }
            ChatTestResponse {
                success: false,
                data: None,
                error: Some(err.message),
                raw: Some(err.trace),
            }
        }
    }
}

#[tauri::command]
pub fn keys_chat_cancel(request_id: String) -> IpcResult<()> {
    if let Some(tok) = key_chat_aborters().lock().unwrap().get(&request_id) {
        tok.cancel();
    }
    IpcResult {
        success: true,
        data: None,
        error: None,
    }
}
