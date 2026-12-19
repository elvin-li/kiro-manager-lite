use crate::accounts::usage_history::{
    append_usage_point, clear_usage_history, prune_key_usage_history,
};
use crate::events::{emit, AppEvent};
use crate::gateway::capability::assert_key_gateway_supported;
use crate::gateway::history::{clear_gateway_history, prune_gateway_history};
use crate::gateway::local_ports::release_ports;
use crate::gateway::server::{
    fetch_account_info, fetch_models, gateway_running, get_gateway_observation, start_gateway,
    stop_gateway, KeyCredential, KeyProvider, ObservationCallback, RegionProvider,
};
use crate::gateway::stats::discard_gateway_stats;
use crate::kiro::chat::list_api_key_models;
use crate::kiro::settings::{
    apply_endpoint_override, endpoint_conflict, is_endpoint_bound, is_kiro_installed,
    restore_endpoint_override, restore_endpoint_override_sync, watch_endpoint_override,
    EndpointSnapshot,
};
use crate::logging::log;
use crate::runtime::spawn;
use crate::store::{get_key_data, set_key_data, view_key_data};
use crate::types::{
    group_ids_of_key, is_key_trashed, AccountGroup, AccountUsage, GatewayPorts, KeyEntry,
    KeyGatewayConflict, KeyGatewayData, KeyGatewayStatus, KeyModelInfo, KiroModelInfo,
};
use crate::utils::{now_ms, truncate_chars};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use uuid::Uuid;

const FORWARD_EVIDENCE_WINDOW_MS: i64 = 30 * 60_000;

static STOP_ENDPOINT_WATCH: OnceLock<Mutex<Option<Box<dyn FnOnce() + Send>>>> = OnceLock::new();
static KEY_SYNC_REVISIONS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();

fn key_sync_revisions() -> &'static Mutex<HashMap<String, u64>> {
    KEY_SYNC_REVISIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn current_key_revision(id: &str) -> u64 {
    key_sync_revisions().lock().unwrap().get(id).copied().unwrap_or(0)
}

fn bump_key_revision(id: &str) {
    let mut map = key_sync_revisions().lock().unwrap();
    let rev = map.entry(id.to_string()).or_insert(0);
    *rev = rev.wrapping_add(1);
}

fn watch_lock() -> &'static Mutex<Option<Box<dyn FnOnce() + Send>>> {
    STOP_ENDPOINT_WATCH.get_or_init(|| Mutex::new(None))
}

fn active_entry(data: &KeyGatewayData) -> Option<&KeyEntry> {
    let active_id = data.active_key_id.as_deref()?;
    data.keys.iter().find(|entry| entry.id == active_id)
}

fn active_credential() -> Option<KeyCredential> {
    let data = view_key_data();
    if !data.enabled {
        return None;
    }
    let entry = active_entry(&data)?;
    Some(KeyCredential {
        id: entry.id.clone(),
        key: entry.key.clone(),
    })
}

fn region() -> String {
    let data = view_key_data();
    active_entry(&data)
        .map(|e| e.region.clone())
        .filter(|r| !r.is_empty())
        .unwrap_or(data.region)
}

fn normalize_region(value: Option<&str>, fallback: &str) -> Result<String, String> {
    static REGION_RE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$").unwrap());
    let next = value.unwrap_or("").trim();
    if next.is_empty() {
        return Ok(fallback.to_string());
    }
    if next.len() > 63 || !REGION_RE.is_match(next) {
        return Err("Region 格式无效，仅支持小写字母、数字和连字符".to_string());
    }
    Ok(next.to_string())
}

fn history_subject_id(id: &str) -> String {
    format!("key:{id}")
}

fn record_key_usage(entry: &KeyEntry) -> bool {
    let (Some(used), Some(total)) = (entry.used_credits, entry.total_credits) else {
        return false;
    };
    if !used.is_finite() || !total.is_finite() {
        return false;
    }
    let usage = AccountUsage {
        current: used,
        limit: total,
        percent_used: if total > 0.0 { used / total } else { 0.0 },
        last_updated: entry.last_checked_at.unwrap_or_else(now_ms),
        ..Default::default()
    };
    append_usage_point(&history_subject_id(&entry.id), &usage)
}

fn original_snapshot(data: &KeyGatewayData) -> EndpointSnapshot {
    data.original_endpoints.clone().unwrap_or_default()
}

fn validate_key(value: &str) -> Result<String, String> {
    let key = value.trim();
    if !key.starts_with("ksk_") {
        return Err("API Key 必须以 ksk_ 开头".to_string());
    }
    if key.len() <= 4 {
        return Err("API Key 格式不正确".to_string());
    }
    Ok(key.to_string())
}

fn validate_ports(krs: u16, cps: u16) -> Result<(), String> {
    if krs < 1024 {
        return Err("KRS 端口必须是 1024–65535 的整数".to_string());
    }
    if cps < 1024 {
        return Err("CPS 端口必须是 1024–65535 的整数".to_string());
    }
    if krs == cps {
        return Err("KRS 与 CPS 端口不能相同".to_string());
    }
    Ok(())
}

fn with_key_group_ids(entry: &mut KeyEntry, ids: &[String]) {
    let mut unique = Vec::new();
    for id in ids {
        if !id.is_empty() && !unique.contains(id) {
            unique.push(id.clone());
        }
    }
    if unique.is_empty() {
        entry.group_id = None;
        entry.group_ids = None;
    } else {
        entry.group_id = Some(unique[0].clone());
        entry.group_ids = Some(unique);
    }
}

pub async fn get_gateway_status(message: Option<&str>, need_restart: bool) -> KeyGatewayStatus {
    let data = get_key_data();
    let running = gateway_running();
    let current_region = region();
    let endpoints_bound = if data.enabled {
        is_endpoint_bound(data.ports.krs, data.ports.cps, &current_region).await
    } else {
        false
    };
    let observation = get_gateway_observation();
    let observed_in_current_session = running && observation.last_forwarded_key_id.is_some();
    let forwarded_recently = observed_in_current_session
        && observation
            .last_forwarded_at
            .map(|ts| now_ms() - ts <= FORWARD_EVIDENCE_WINDOW_MS)
            .unwrap_or(false);
    let ide_taken_over = running && (endpoints_bound || forwarded_recently);

    KeyGatewayStatus {
        enabled: data.enabled,
        running,
        active_key_id: if data.enabled {
            data.active_key_id.clone()
        } else {
            None
        },
        last_forwarded_key_id: if observed_in_current_session {
            observation.last_forwarded_key_id
        } else {
            None
        },
        last_forwarded_at: if observed_in_current_session {
            observation.last_forwarded_at
        } else {
            None
        },
        observed_in_current_session,
        ide_taken_over,
        endpoints_hijacked: data.enabled && running && !endpoints_bound,
        region: current_region,
        ports: data.ports,
        endpoints_bound,
        need_restart,
        settings_path: data.settings_path,
        message: message.map(|s| s.to_string()),
    }
}

async fn emit_status(message: Option<&str>, need_restart: bool) -> KeyGatewayStatus {
    let status = get_gateway_status(message, need_restart).await;
    emit(AppEvent::KeyGatewayChanged(status.clone()));
    status
}

fn emit_status_async(message: Option<String>) {
    spawn(async move {
        let _ = emit_status(message.as_deref(), false).await;
    });
}

fn start_endpoint_watch(ports: &GatewayPorts) {
    stop_endpoint_watcher();
    let stop = watch_endpoint_override(
        ports.krs,
        ports.cps,
        Arc::new(region),
        Arc::new(|settings_path: String| {
            let mut latest = get_key_data();
            latest.settings_path = Some(settings_path.clone());
            set_key_data(latest);
            log(
                "warn",
                &format!("[KeyGateway] Kiro 端点被外部改写，已自动改回本地网关：{settings_path}"),
            );
            emit_status_async(Some(
                "检测到 Kiro IDE 端点被改写，已自动恢复为本地网关".to_string(),
            ));
        }),
        Arc::new(|message: String| {
            log("warn", &format!("[KeyGateway] 端点守护异常：{message}"));
        }),
    );
    *watch_lock().lock().unwrap() = Some(stop);
}

fn stop_endpoint_watcher() {
    let stop = watch_lock().lock().unwrap().take();
    if let Some(fn_stop) = stop {
        fn_stop();
    }
}

pub fn load_keys() -> KeyGatewayData {
    let data = get_key_data();
    let key_ids: Vec<String> = data.keys.iter().map(|entry| entry.id.clone()).collect();
    prune_key_usage_history(&key_ids);
    prune_gateway_history(&key_ids);
    for entry in &data.keys {
        record_key_usage(entry);
    }
    data
}

pub fn add_key(value: &str, note: Option<&str>, key_region: Option<&str>) -> Result<KeyGatewayData, String> {
    let key = validate_key(value)?;
    let mut data = get_key_data();
    if data.keys.iter().any(|entry| entry.key == key) {
        return Err("该 API Key 已存在".to_string());
    }
    let entry_region = normalize_region(key_region, &data.region)?;
    let trimmed_note = note
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let entry = KeyEntry {
        id: Uuid::new_v4().to_string(),
        key,
        note: trimmed_note,
        region: entry_region.clone(),
        created_at: now_ms(),
        ..Default::default()
    };
    data.keys.push(entry);
    data.region = entry_region;
    set_key_data(data.clone());
    Ok(data)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportKeysResult {
    pub data: KeyGatewayData,
    pub added: usize,
    pub skipped: usize,
    pub invalid: usize,
}

pub fn import_keys(text: &str, key_region: Option<&str>) -> Result<ImportKeysResult, String> {
    let mut data = get_key_data();
    let mut existing: HashSet<String> = data.keys.iter().map(|e| e.key.clone()).collect();
    let entry_region = normalize_region(key_region, &data.region)?;
    let mut added = 0usize;
    let mut skipped = 0usize;
    let mut invalid = 0usize;

    for raw in text.lines() {
        let key = raw.trim();
        if key.is_empty() {
            continue;
        }
        if !key.starts_with("ksk_") || key.len() <= 4 {
            invalid += 1;
            continue;
        }
        if !existing.insert(key.to_string()) {
            skipped += 1;
            continue;
        }
        data.keys.push(KeyEntry {
            id: Uuid::new_v4().to_string(),
            key: key.to_string(),
            region: entry_region.clone(),
            created_at: now_ms(),
            ..Default::default()
        });
        added += 1;
    }

    if added > 0 {
        data.region = entry_region;
    }
    set_key_data(data.clone());
    Ok(ImportKeysResult {
        data,
        added,
        skipped,
        invalid,
    })
}

pub fn update_key(id: &str, note: &str) -> Result<KeyGatewayData, String> {
    let mut data = get_key_data();
    let Some(entry) = data.keys.iter_mut().find(|item| item.id == id) else {
        return Err("未找到该 API Key".to_string());
    };
    let trimmed = note.trim();
    entry.note = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    };
    set_key_data(data.clone());
    Ok(data)
}

pub fn set_key_groups(groups: Vec<AccountGroup>) -> KeyGatewayData {
    let mut data = get_key_data();
    let mut seen = HashSet::new();
    let mut next = Vec::new();
    for raw in groups {
        let name = raw.name.trim().to_string();
        let id = raw.id;
        if id.is_empty() || name.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        next.push(AccountGroup {
            id,
            name,
            order: next.len() as i64,
        });
    }
    data.groups = Some(next);
    for entry in &mut data.keys {
        let ids = group_ids_of_key(entry);
        let kept: Vec<String> = ids.into_iter().filter(|id| seen.contains(id)).collect();
        with_key_group_ids(entry, &kept);
    }
    set_key_data(data.clone());
    data
}

pub fn set_keys_note(ids: &[String], note: &str) -> KeyGatewayData {
    let mut data = get_key_data();
    let target: HashSet<&str> = ids.iter().map(String::as_str).filter(|s| !s.is_empty()).collect();
    let trimmed = note.trim();
    let value = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    };
    for entry in &mut data.keys {
        if target.contains(entry.id.as_str()) {
            entry.note = value.clone();
        }
    }
    set_key_data(data.clone());
    data
}

pub fn set_keys_group(ids: &[String], group_ids: &[String]) -> Result<KeyGatewayData, String> {
    let mut data = get_key_data();
    let existing: HashSet<&str> = data
        .groups
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|g| g.id.as_str())
        .collect();
    if group_ids.iter().any(|id| !existing.contains(id.as_str())) {
        return Err("未找到该分组".to_string());
    }
    let target: HashSet<&str> = ids.iter().map(String::as_str).filter(|s| !s.is_empty()).collect();
    for entry in &mut data.keys {
        if target.contains(entry.id.as_str()) {
            with_key_group_ids(entry, group_ids);
        }
    }
    set_key_data(data.clone());
    Ok(data)
}

pub fn set_keys_trashed(ids: &[String], trashed: bool) -> Result<KeyGatewayData, String> {
    let mut data = get_key_data();
    let target: HashSet<&str> = ids.iter().map(String::as_str).filter(|s| !s.is_empty()).collect();
    if trashed && data.enabled {
        if let Some(active) = data.active_key_id.as_deref() {
            if target.contains(active) {
                return Err(
                    "当前接管中使用的 Key 不能放入回收站，请先选择其它 Key 或关闭接管"
                        .to_string(),
                );
            }
        }
    }
    let now = now_ms();
    for entry in &mut data.keys {
        if !target.contains(entry.id.as_str()) {
            continue;
        }
        if trashed {
            if !is_key_trashed(entry) {
                entry.trashed_at = Some(now);
            }
        } else {
            entry.trashed_at = None;
        }
    }
    set_key_data(data.clone());
    Ok(data)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyDataStatusResult {
    pub data: KeyGatewayData,
    pub status: KeyGatewayStatus,
}

async fn rebind_endpoints_for_region(next_region: &str) -> Result<bool, String> {
    let data = get_key_data();
    if !data.enabled {
        return Ok(false);
    }
    if is_endpoint_bound(data.ports.krs, data.ports.cps, next_region).await {
        return Ok(false);
    }
    let applied = apply_endpoint_override(data.ports.krs, data.ports.cps, next_region).await?;
    let mut latest = get_key_data();
    latest.settings_path = Some(applied.settings_path);
    set_key_data(latest);
    log(
        "info",
        &format!("[KeyGateway] 端点映射已按区域 {next_region} 重写"),
    );
    Ok(applied.changed)
}

pub async fn update_key_region(id: &str, new_region: &str) -> Result<KeyDataStatusResult, String> {
    let mut data = get_key_data();
    let next = normalize_region(Some(new_region), "")?;
    if next.is_empty() {
        return Err("Region 不能为空".to_string());
    }
    let Some(entry) = data.keys.iter_mut().find(|item| item.id == id) else {
        return Err("未找到该 API Key".to_string());
    };
    if entry.region == next {
        let status = get_gateway_status(None, false).await;
        return Ok(KeyDataStatusResult { data, status });
    }

    entry.region = next.clone();
    entry.subscription = None;
    entry.tier = None;
    entry.used_credits = None;
    entry.total_credits = None;
    entry.base_used_credits = None;
    entry.base_total_credits = None;
    entry.bonus_used_credits = None;
    entry.bonus_total_credits = None;
    entry.bonuses = None;
    entry.next_reset_at = None;
    entry.email = None;
    entry.user_id = None;
    entry.last_checked_at = None;
    entry.last_error = None;
    entry.last_chat_error = None;
    entry.last_chat_checked_at = None;
    data.region = next.clone();
    let is_active = data.enabled && data.active_key_id.as_deref() == Some(id);
    set_key_data(data);
    bump_key_revision(id);

    clear_usage_history(&history_subject_id(id));
    clear_gateway_history(Some(id));
    log("info", &format!("[KeyGateway] Key {id} 区域已改为 {next}"));

    let changed = if is_active {
        rebind_endpoints_for_region(&next).await?
    } else {
        false
    };
    let msg = if is_active {
        format!("当前 Key 区域已改为 {next}，后续网关请求立即生效，请重新同步额度")
    } else {
        format!("区域已改为 {next}，请重新同步该 Key 的额度")
    };
    let status = emit_status(Some(&msg), changed).await;
    Ok(KeyDataStatusResult {
        data: get_key_data(),
        status,
    })
}

pub fn delete_key(id: &str) -> Result<KeyGatewayData, String> {
    let mut data = get_key_data();
    if data.enabled && data.active_key_id.as_deref() == Some(id) {
        return Err("该 Key 已被选为接管 Key，请先选择其它 Key 或关闭接管".to_string());
    }
    let before = data.keys.len();
    data.keys.retain(|entry| entry.id != id);
    if data.keys.len() == before {
        return Err("未找到该 API Key".to_string());
    }
    if data.active_key_id.as_deref() == Some(id) {
        data.active_key_id = None;
    }
    set_key_data(data.clone());
    bump_key_revision(id);
    clear_usage_history(&history_subject_id(id));
    discard_gateway_stats(id);
    Ok(data)
}

pub async fn select_key(id: &str) -> Result<KeyDataStatusResult, String> {
    let mut data = get_key_data();
    if !data.enabled {
        return Err("API Key 网关未开启，请开启网关后再切换".to_string());
    }
    let Some(target) = data.keys.iter().find(|entry| entry.id == id) else {
        return Err("未找到该 API Key".to_string());
    };
    let target_region = target.region.clone();
    data.active_key_id = Some(id.to_string());
    set_key_data(data);
    log("info", &format!("[KeyGateway] 接管 Key 已选择为 {id}"));

    let changed = rebind_endpoints_for_region(&target_region).await?;
    let status = emit_status(Some("接管 Key 已更新，下一次网关请求使用新 Key"), changed).await;
    Ok(KeyDataStatusResult {
        data: get_key_data(),
        status,
    })
}

pub async fn list_key_models(id: &str) -> Result<Vec<KeyModelInfo>, String> {
    let data = get_key_data();
    let Some(entry) = data.keys.iter().find(|item| item.id == id) else {
        return Err("未找到该 API Key".to_string());
    };
    let result = fetch_models(&entry.region, &entry.key).await?;
    Ok(result.models)
}

pub async fn list_key_model_details(id: &str) -> Result<Vec<KiroModelInfo>, String> {
    let data = view_key_data();
    let Some(entry) = data.keys.iter().find(|item| item.id == id) else {
        return Err("未找到该 API Key".to_string());
    };
    list_api_key_models(&entry.key, &entry.region).await
}

pub fn record_chat_test_result(id: &str, error: Option<&str>) -> KeyGatewayData {
    let mut data = get_key_data();
    if let Some(entry) = data.keys.iter_mut().find(|item| item.id == id) {
        entry.last_chat_error = error.map(|e| truncate_chars(e, 500));
        entry.last_chat_checked_at = Some(now_ms());
        set_key_data(data.clone());
    }
    data
}

pub async fn sync_key(id: &str) -> Result<KeyGatewayData, String> {
    let start_rev = current_key_revision(id);
    let snapshot = get_key_data();
    let Some(source) = snapshot.keys.iter().find(|item| item.id == id).cloned() else {
        return Err("未找到该 API Key".to_string());
    };

    let info = match fetch_account_info(&source.region, &source.key).await {
        Ok(i) => i,
        Err(err) => {
            let mut latest = get_key_data();
            if current_key_revision(id) == start_rev {
                if let Some(current) = latest.keys.iter_mut().find(|item| item.id == id) {
                    if current.key == source.key && current.region == source.region {
                        current.last_error = Some(err.clone());
                        current.last_checked_at = Some(now_ms());
                        set_key_data(latest);
                    }
                }
            }
            return Err(err);
        }
    };

    let mut latest = get_key_data();
    if current_key_revision(id) != start_rev {
        return Err("API Key 区域或状态已变更，已忽略陈旧的用量同步结果".to_string());
    }
    let Some(current) = latest.keys.iter_mut().find(|item| item.id == id) else {
        return Err("API Key 已被删除或替换".to_string());
    };
    if current.key != source.key || current.region != source.region {
        return Err("API Key 已被删除或替换".to_string());
    }

    // 仅更新同步字段，保留用户并发编辑过的 region、note、groupId、groupIds、trashedAt
    current.subscription = Some(info.subscription_title);
    current.tier = Some(info.tier);
    current.used_credits = info.used;
    current.total_credits = info.total;
    current.base_used_credits = info.base_used;
    current.base_total_credits = info.base_limit;
    current.bonus_used_credits = info.bonus_used;
    current.bonus_total_credits = info.bonus_limit;
    current.bonuses = if info.bonuses.is_empty() {
        None
    } else {
        Some(info.bonuses)
    };
    current.next_reset_at = info.next_reset_at;
    if info.email.is_some() {
        current.email = info.email;
    }
    if info.user_id.is_some() {
        current.user_id = info.user_id;
    }
    current.last_checked_at = Some(now_ms());
    current.last_error = None;

    let current_clone = current.clone();
    set_key_data(latest.clone());
    record_key_usage(&current_clone);
    Ok(latest)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncKeyEntryResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry: Option<KeyEntry>,
}

pub async fn sync_key_entry(id: &str) -> SyncKeyEntryResult {
    match sync_key(id).await {
        Ok(data) => SyncKeyEntryResult {
            ok: true,
            error: None,
            entry: data.keys.into_iter().find(|k| k.id == id),
        },
        Err(err) => SyncKeyEntryResult {
            ok: false,
            error: Some(err),
            entry: view_key_data().keys.into_iter().find(|k| k.id == id),
        },
    }
}

pub async fn inspect_gateway_conflict() -> Option<KeyGatewayConflict> {
    if let Err(message) = crate::kiro::ide::assert_ide_free() {
        return Some(KeyGatewayConflict {
            message,
            endpoints: Vec::new(),
            ports: Vec::new(),
        });
    }
    let data = get_key_data();
    if !is_kiro_installed() {
        return None;
    }
    endpoint_conflict(data.ports.krs, data.ports.cps, &region()).await
}

async fn release_conflicting_gateways(conflict: &KeyGatewayConflict) -> String {
    log(
        "warn",
        &format!(
            "[KeyGateway] 强制接管：原接管端点 {}",
            conflict.endpoints.join("、")
        ),
    );
    let results = if conflict.ports.is_empty() {
        Vec::new()
    } else {
        release_ports(&conflict.ports).await
    };

    let failed: Vec<String> = results
        .iter()
        .filter(|item| !item.stopped)
        .map(|item| item.port.to_string())
        .collect();
    if !failed.is_empty() {
        return format!(
            "已强制接管 Kiro IDE 端点，但 {} 端口仍被占用，请手动关闭对应程序",
            failed.join("、")
        );
    }

    let stopped_ports: Vec<String> = results
        .iter()
        .filter(|item| !item.pids.is_empty())
        .map(|item| item.port.to_string())
        .collect();
    if !stopped_ports.is_empty() {
        format!(
            "已关闭其它本地网关（端口 {}）并强制接管 Kiro IDE 端点",
            stopped_ports.join("、")
        )
    } else {
        "已强制接管 Kiro IDE 端点，未发现仍在运行的其它本地网关进程".to_string()
    }
}

pub async fn enable_gateway(key_id: Option<&str>, force: bool) -> Result<KeyGatewayStatus, String> {
    let data = get_key_data();
    validate_ports(data.ports.krs, data.ports.cps)?;
    if data.keys.is_empty() {
        return Err("请先添加 API Key，再开启网关".to_string());
    }
    let selected_id = key_id.or(data.active_key_id.as_deref());
    let Some(selected) = selected_id.and_then(|id| data.keys.iter().find(|e| e.id == id)).cloned()
    else {
        return Err("请先选择一个 API Key，再开启网关".to_string());
    };
    if !is_kiro_installed() {
        return Err("未找到 Kiro IDE 用户数据目录，请先安装并启动一次 Kiro IDE".to_string());
    }
    assert_key_gateway_supported().await?;
    crate::kiro::ide::assert_ide_free()?;

    let conflict = endpoint_conflict(data.ports.krs, data.ports.cps, &selected.region).await;
    if let Some(ref c) = conflict {
        if !force {
            return Err(c.message.clone());
        }
    }
    let forced_note = if let Some(ref c) = conflict {
        release_conflicting_gateways(c).await
    } else {
        String::new()
    };

    let pending_cred = KeyCredential {
        id: selected.id.clone(),
        key: selected.key.clone(),
    };
    let cred_provider: KeyProvider =
        Arc::new(move || active_credential().or_else(|| Some(pending_cred.clone())));
    let reg_provider: RegionProvider = Arc::new(region);
    let obs_cb: ObservationCallback = Arc::new(|_| emit_status_async(None));

    let mut applied_original: Option<(EndpointSnapshot, String)> = None;

    let res: Result<KeyGatewayStatus, String> = async {
        start_gateway(
            data.ports.krs,
            data.ports.cps,
            cred_provider,
            reg_provider,
            Some(obs_cb),
        )
        .await?;

        let applied =
            apply_endpoint_override(data.ports.krs, data.ports.cps, &selected.region).await?;
        let changed = applied.changed;
        let settings_path = applied.settings_path.clone();
        applied_original = Some((applied.original.clone(), settings_path.clone()));

        let mut latest = get_key_data();
        let valid = latest
            .keys
            .iter()
            .any(|entry| entry.id == selected.id && entry.key == selected.key);
        if !valid {
            return Err("所选 API Key 已被删除或替换，请重新选择".to_string());
        }
        latest.active_key_id = Some(selected.id.clone());
        latest.enabled = true;
        if latest.original_endpoints.is_none() {
            latest.original_endpoints = Some(applied.original);
        }
        latest.settings_path = Some(settings_path.clone());
        set_key_data(latest);

        start_endpoint_watch(&data.ports);
        log(
            "info",
            &format!("[KeyGateway] 已开启接管，settings={settings_path}"),
        );
        let opened = "API Key 接管已开启，请重启 Kiro IDE 使端点生效";
        let msg = if forced_note.is_empty() {
            opened.to_string()
        } else {
            format!("{forced_note}；{opened}")
        };
        Ok(emit_status(Some(&msg), changed).await)
    }
    .await;

    match res {
        Ok(status) => Ok(status),
        Err(err) => {
            stop_endpoint_watcher();
            stop_gateway();
            if let Some((orig, path)) = applied_original {
                let _ = restore_endpoint_override(&orig, Some(path.as_str())).await;
            } else if data.enabled {
                let orig = original_snapshot(&data);
                let _ = restore_endpoint_override(&orig, data.settings_path.as_deref()).await;
            }
            let mut failed = get_key_data();
            failed.enabled = false;
            failed.active_key_id = None;
            failed.original_endpoints = None;
            failed.settings_path = None;
            set_key_data(failed);
            Err(err)
        }
    }
}

pub async fn disable_gateway() -> Result<KeyGatewayStatus, String> {
    let snapshot = get_key_data();
    stop_endpoint_watcher();
    let original = original_snapshot(&snapshot);
    let result =
        restore_endpoint_override(&original, snapshot.settings_path.as_deref()).await?;
    stop_gateway();

    if is_endpoint_bound(snapshot.ports.krs, snapshot.ports.cps, &region()).await {
        log(
            "warn",
            "[KeyGateway] 还原后端点又被指回本地网关，重新还原一次",
        );
        let _ = restore_endpoint_override(&original, snapshot.settings_path.as_deref()).await;
    }

    let mut latest = get_key_data();
    latest.enabled = false;
    latest.active_key_id = None;
    latest.original_endpoints = None;
    latest.settings_path = None;
    set_key_data(latest);
    log(
        "info",
        "[KeyGateway] 已关闭接管、清除当前 Key 并恢复 Kiro 官方端点",
    );
    Ok(emit_status(
        Some("API Key 接管已关闭，当前 Key 已清除；请重启 Kiro IDE 恢复官方服务"),
        result.changed,
    )
    .await)
}

pub async fn configure_gateway(ports: Option<GatewayPorts>) -> Result<KeyDataStatusResult, String> {
    let mut data = get_key_data();
    let next_ports = ports.unwrap_or_else(|| data.ports.clone());
    validate_ports(next_ports.krs, next_ports.cps)?;
    if data.enabled {
        return Err("请先关闭接管，再修改端口".to_string());
    }
    data.ports = next_ports;
    set_key_data(data.clone());
    let status = emit_status(Some("网关配置已保存"), false).await;
    Ok(KeyDataStatusResult { data, status })
}

/// Initialize the key gateway service on app startup and restore prior takeover if enabled.
pub async fn initialize_key_service() {
    let mut data = get_key_data();
    if !data.enabled {
        let _ = emit_status(None, false).await;
        return;
    }
    if let Err(err) = enable_gateway(None, false).await {
        stop_endpoint_watcher();
        stop_gateway();
        let orig = original_snapshot(&data);
        let _ = restore_endpoint_override(&orig, data.settings_path.as_deref()).await;
        data.enabled = false;
        data.original_endpoints = None;
        data.settings_path = None;
        set_key_data(data);
        log("error", &format!("[KeyGateway] 启动恢复失败：{err}"));
        let _ = emit_status(Some(&format!("上次的 API Key 接管恢复失败：{err}")), false).await;
    }
}

/// Synchronously restore Kiro IDE settings.json endpoints and stop servers before exit.
pub fn shutdown_key_service_sync() {
    stop_endpoint_watcher();
    let data = get_key_data();
    if data.enabled {
        let orig = original_snapshot(&data);
        restore_endpoint_override_sync(&orig, data.settings_path.as_deref());
    }
    stop_gateway();
}
