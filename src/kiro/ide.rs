// KRS handles chat. CPS supplies the model picker and keeps account operations on Kiro.
use crate::kiro::ide_bridge::{handle_ide_request, IdeDestination};
use crate::kiro::ide_models::{cached_catalog, relay_catalog, IDE_PROTOCOLS};
use crate::kiro::settings::{kiro_settings_path, parse_jsonc};
use crate::logging::log;
use crate::store::{
    flush_store, get_key_data, get_proxy_client_backup, get_proxy_client_connection,
    get_proxy_config, get_proxy_models, get_relay_provider, peek_relay_client_key,
    set_proxy_client_backup, ProxyClientBackup, ProxyClientBackupFile,
};
use crate::types::ProxyClientConnection;
use crate::utils::{now_ms, write_file_atomic_sync};
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::Response;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

const TARGET: &str = "kiroIde";
const KRS_KEY: &str = "codewhisperer.config.krsEndpoints";
const CPS_KEY: &str = "codewhisperer.config.cpsEndpoints";
const PREFIX: &str = "/kiro-ide/";
const REDIRECT_REGIONS: &[&str] = &["us-east-1", "eu-central-1"];

static PORTS: OnceLock<Mutex<HashMap<String, u16>>> = OnceLock::new();

fn ports() -> &'static Mutex<HashMap<String, u16>> {
    PORTS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct IdeEndpointEntry {
    region: String,
    endpoint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IdeOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    original: Option<Vec<IdeEndpointEntry>>,
    applied: Vec<IdeEndpointEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IdeSnapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    original: Option<Vec<IdeEndpointEntry>>,
    applied: Vec<IdeEndpointEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    control: Option<IdeOverride>,
}

struct SettingsDoc {
    raw: String,
    has_bom: bool,
    obj: Map<String, Value>,
}

fn read_settings(file: &Path) -> Result<SettingsDoc, String> {
    let raw = if file.exists() {
        std::fs::read_to_string(file).map_err(|e| format!("读取 Kiro 设置失败：{e}"))?
    } else {
        "{}".to_string()
    };
    let has_bom = raw.starts_with('\u{feff}');
    let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let obj = parse_jsonc(if text.trim().is_empty() { "{}" } else { text })
        .map_err(|_| format!("Kiro 端点配置解析失败：{}", file.display()))?;
    for key in [KRS_KEY, CPS_KEY] {
        if let Some(v) = obj.get(key) {
            if !v.is_array() {
                return Err(format!("Kiro 端点配置格式异常：{}", file.display()));
            }
        }
    }
    Ok(SettingsDoc { raw, has_bom, obj })
}

fn value_to_entries(v: Option<&Value>) -> Option<Vec<IdeEndpointEntry>> {
    let arr = v?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object()?;
        let region = obj.get("region")?.as_str()?.to_string();
        let endpoint = obj.get("endpoint")?.as_str()?.to_string();
        out.push(IdeEndpointEntry { region, endpoint });
    }
    Some(out)
}

fn entries_match_json(current: Option<&Value>, expected: Option<&[IdeEndpointEntry]>) -> bool {
    match (current, expected) {
        (None, None) => true,
        (Some(cur), Some(exp)) => value_to_entries(Some(cur)).as_deref() == Some(exp),
        _ => false,
    }
}

pub fn is_local_url(endpoint: &str) -> bool {
    let Ok(u) = url::Url::parse(endpoint.trim()) else {
        return false;
    };
    if !matches!(u.scheme(), "http" | "https") {
        return false;
    }
    match u.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    }
}

fn is_owned_route_url(endpoint: &str) -> bool {
    let Some(rest) = endpoint.strip_prefix("http://127.0.0.1:") else {
        return false;
    };
    let Some((port_str, after)) = rest.split_once("/kiro-ide/") else {
        return false;
    };
    !port_str.is_empty()
        && port_str.bytes().all(|b| b.is_ascii_digit())
        && after.len() == 48
        && after.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn random_route_token() -> String {
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn write_endpoints(
    file: &Path,
    doc: &SettingsDoc,
    changes: &[(String, Option<Vec<IdeEndpointEntry>>)],
) -> Result<(), String> {
    let mut next_obj = doc.obj.clone();
    let mut changed = false;
    for (key, value) in changes {
        if !entries_match_json(next_obj.get(key), value.as_deref()) {
            changed = true;
            match value {
                Some(entries) => {
                    let val = serde_json::to_value(entries).map_err(|e| e.to_string())?;
                    next_obj.insert(key.clone(), val);
                }
                None => {
                    next_obj.remove(key);
                }
            }
        }
    }
    if !changed {
        return Ok(());
    }
    let mut serialized = serde_json::to_string_pretty(&next_obj).map_err(|e| e.to_string())?;
    serialized.push('\n');
    let next_text = if doc.has_bom {
        format!("\u{feff}{serialized}")
    } else {
        serialized
    };
    if file.exists() {
        let now_raw = std::fs::read_to_string(file).unwrap_or_default();
        if now_raw != doc.raw {
            return Err(format!("Kiro 端点文件在写入前已被修改：{}", file.display()));
        }
    }
    write_file_atomic_sync(file, next_text.as_bytes()).map_err(|e| e.to_string())?;
    let verified = read_settings(file);
    let ok = match verified {
        Ok(v) => changes
            .iter()
            .all(|(k, val)| entries_match_json(v.obj.get(k), val.as_deref())),
        Err(_) => false,
    };
    if !ok {
        if std::fs::read_to_string(file).ok().as_deref() == Some(next_text.as_str()) {
            let _ = write_file_atomic_sync(file, doc.raw.as_bytes());
        }
        return Err(format!("Kiro 端点写入校验失败：{}", file.display()));
    }
    Ok(())
}

struct SavedRecord {
    file: ProxyClientBackupFile,
    snapshot: IdeSnapshot,
}

fn saved() -> Option<SavedRecord> {
    let backup = get_proxy_client_backup(TARGET)?;
    let file = backup.files.into_iter().next()?;
    let expected = kiro_settings_path().to_string_lossy().into_owned();
    if file.path != expected {
        return None;
    }
    let snapshot: IdeSnapshot = serde_json::from_str(&file.content).ok()?;
    if snapshot.applied.is_empty() {
        return None;
    }
    Some(SavedRecord { file, snapshot })
}

pub fn assert_ide_free() -> Result<(), String> {
    if get_proxy_client_backup(TARGET).is_some() {
        return Err("Kiro IDE 已被 Kiro Manager Lite · Kiro IDE 接管，请先断开连接".to_string());
    }
    Ok(())
}

pub fn ide_port(mode: &str) -> Option<u16> {
    ports().lock().unwrap().get(mode).copied()
}

pub fn apply_ide(mode: &str, resume: bool) -> Result<(), String> {
    let Some(port) = ide_port(mode) else {
        return Err(format!(
            "Kiro IDE 端点未就绪：{}",
            kiro_settings_path().display()
        ));
    };
    let file = kiro_settings_path();
    let doc = read_settings(&file)?;
    let before = get_proxy_client_backup(TARGET);
    let previous = saved();
    let base = format!("http://127.0.0.1:{port}{PREFIX}");

    if get_key_data().enabled || (before.is_some() && previous.is_none()) {
        return Err("Kiro IDE 已被其他网关接管".to_string());
    }

    let make_override = |key: &str, saved_pair: Option<&IdeOverride>| -> Result<IdeOverride, String> {
        let owns = saved_pair
            .is_some_and(|sp| entries_match_json(doc.obj.get(key), Some(&sp.applied)));
        let original = if owns {
            saved_pair.and_then(|sp| sp.original.clone())
        } else {
            value_to_entries(doc.obj.get(key))
        };
        if let Some(ref orig_entries) = original {
            if orig_entries.iter().any(|e| is_local_url(&e.endpoint)) {
                return Err("Kiro IDE 已被其他本地网关接管".to_string());
            }
        }
        let mut applied: Vec<IdeEndpointEntry> = REDIRECT_REGIONS
            .iter()
            .map(|region| {
                let old_ep = if resume {
                    saved_pair
                        .and_then(|sp| sp.applied.iter().find(|e| e.region == *region))
                        .map(|e| e.endpoint.as_str())
                        .filter(|ep| ep.starts_with(&base))
                } else {
                    None
                };
                let endpoint = match old_ep {
                    Some(ep) => ep.to_string(),
                    None => format!("{base}{}", random_route_token()),
                };
                IdeEndpointEntry {
                    region: (*region).to_string(),
                    endpoint,
                }
            })
            .collect();
        if let Some(ref orig_entries) = original {
            for entry in orig_entries {
                if !REDIRECT_REGIONS.contains(&entry.region.as_str()) {
                    applied.push(entry.clone());
                }
            }
        }
        Ok(IdeOverride { original, applied })
    };

    let prev_runtime = previous.as_ref().map(|p| IdeOverride {
        original: p.snapshot.original.clone(),
        applied: p.snapshot.applied.clone(),
    });
    let prev_control = previous.as_ref().and_then(|p| p.snapshot.control.as_ref());

    let runtime = make_override(KRS_KEY, prev_runtime.as_ref())?;
    let control = make_override(CPS_KEY, prev_control)?;
    let snapshot = IdeSnapshot {
        original: runtime.original.clone(),
        applied: runtime.applied.clone(),
        control: Some(control.clone()),
    };
    let content = serde_json::to_string(&snapshot).map_err(|e| e.to_string())?;
    let backup = ProxyClientBackup {
        saved_at: before.as_ref().map(|b| b.saved_at).unwrap_or_else(now_ms),
        files: vec![ProxyClientBackupFile {
            path: file.to_string_lossy().into_owned(),
            existed: previous
                .as_ref()
                .map(|p| p.file.existed)
                .unwrap_or_else(|| file.exists()),
            content,
        }],
    };
    set_proxy_client_backup(TARGET, Some(backup));
    flush_store();
    let changes = vec![
        (KRS_KEY.to_string(), Some(runtime.applied)),
        (CPS_KEY.to_string(), Some(control.applied)),
    ];
    if let Err(e) = write_endpoints(&file, &doc, &changes) {
        set_proxy_client_backup(TARGET, before);
        flush_store();
        return Err(e);
    }
    Ok(())
}

pub fn restore_ide() -> Result<(), String> {
    let Some(record) = saved() else {
        return Ok(());
    };
    let file_path = Path::new(&record.file.path);
    if !file_path.exists() {
        return Ok(());
    }
    let doc = read_settings(file_path)?;
    let mut changes: Vec<(String, Option<Vec<IdeEndpointEntry>>)> = Vec::new();

    let mut restore_one = |key: &str, original: Option<&Vec<IdeEndpointEntry>>, applied: &[IdeEndpointEntry]| {
        if entries_match_json(doc.obj.get(key), Some(applied)) {
            changes.push((key.to_string(), original.cloned()));
            return;
        }
        let current = value_to_entries(doc.obj.get(key)).unwrap_or_default();
        let owned: Vec<&IdeEndpointEntry> = applied
            .iter()
            .filter(|e| is_owned_route_url(&e.endpoint))
            .collect();
        let mut remaining: Vec<IdeEndpointEntry> = current
            .iter()
            .filter(|e| !owned.iter().any(|o| o.endpoint == e.endpoint))
            .cloned()
            .collect();
        if remaining.len() == current.len() {
            return;
        }
        if let Some(orig) = original {
            for entry in orig {
                let replaced_our_entry = current.iter().any(|c| {
                    c.region == entry.region && owned.iter().any(|o| o.endpoint == c.endpoint)
                });
                if replaced_our_entry && !remaining.iter().any(|r| r.region == entry.region) {
                    remaining.push(entry.clone());
                }
            }
        }
        changes.push((key.to_string(), Some(remaining)));
    };

    restore_one(
        KRS_KEY,
        record.snapshot.original.as_ref(),
        &record.snapshot.applied,
    );
    if let Some(ref ctrl) = record.snapshot.control {
        restore_one(CPS_KEY, ctrl.original.as_ref(), &ctrl.applied);
    }

    let only_removed_keys = !record.file.existed
        && !doc.obj.is_empty()
        && doc.obj.keys().all(|k| {
            changes
                .iter()
                .any(|(ck, cv)| ck == k && cv.is_none())
        });
    if only_removed_keys {
        let _ = std::fs::remove_file(file_path);
        Ok(())
    } else {
        write_endpoints(file_path, &doc, &changes)
    }
}

pub fn ide_applied_for(mode: &str, base_url: &str) -> bool {
    let conn = get_proxy_client_connection(TARGET);
    let mode_matches = match (mode, &conn) {
        ("local", Some(ProxyClientConnection::Local)) => true,
        ("relay", Some(ProxyClientConnection::Relay { .. })) => true,
        _ => false,
    };
    if !mode_matches {
        return false;
    }
    let Some(record) = saved() else {
        return false;
    };
    let Some(ref ctrl) = record.snapshot.control else {
        return false;
    };
    let Ok(doc) = read_settings(Path::new(&record.file.path)) else {
        return false;
    };
    let expected_prefix = format!("{base_url}{PREFIX}");
    let matches_pair = |key: &str, applied: &[IdeEndpointEntry]| {
        applied
            .first()
            .is_some_and(|e| e.endpoint.starts_with(&expected_prefix))
            && entries_match_json(doc.obj.get(key), Some(applied))
    };
    matches_pair(KRS_KEY, &record.snapshot.applied) && matches_pair(CPS_KEY, &ctrl.applied)
}

pub fn is_ide_applied() -> bool {
    let Some(conn) = get_proxy_client_connection(TARGET) else {
        return false;
    };
    let mode = match conn {
        ProxyClientConnection::Local => "local",
        ProxyClientConnection::Relay { .. } => "relay",
    };
    let Some(port) = ide_port(mode) else {
        return false;
    };
    let base_url = format!("http://127.0.0.1:{port}");
    ide_applied_for(mode, &base_url)
}

pub fn pause_ide(mode: &str) {
    ports().lock().unwrap().remove(mode);
    let conn = get_proxy_client_connection(TARGET);
    let matches = match (mode, &conn) {
        ("local", Some(ProxyClientConnection::Local)) => true,
        ("relay", Some(ProxyClientConnection::Relay { .. })) => true,
        _ => false,
    };
    if !matches {
        return;
    }
    if restore_ide().is_err() {
        log("warn", "[Kiro IDE] Could not restore runtime endpoint");
    }
}

pub fn ide_listening(mode: &str, port: u16) {
    ports().lock().unwrap().insert(mode.to_string(), port);
    let conn = get_proxy_client_connection(TARGET);
    let matches = match (mode, &conn) {
        ("local", Some(ProxyClientConnection::Local)) => true,
        ("relay", Some(ProxyClientConnection::Relay { .. })) => true,
        _ => false,
    };
    if !matches || get_key_data().enabled {
        return;
    }
    let Some(record) = saved() else {
        return;
    };
    let Ok(doc) = read_settings(Path::new(&record.file.path)) else {
        return;
    };
    let changed = |key: &str, orig: Option<&[IdeEndpointEntry]>, applied: &[IdeEndpointEntry]| {
        !entries_match_json(doc.obj.get(key), orig)
            && !entries_match_json(doc.obj.get(key), Some(applied))
    };
    if changed(
        KRS_KEY,
        record.snapshot.original.as_deref(),
        &record.snapshot.applied,
    ) {
        return;
    }
    if let Some(ref ctrl) = record.snapshot.control {
        if changed(CPS_KEY, ctrl.original.as_deref(), &ctrl.applied) {
            return;
        }
    }
    if mode == "relay" && destination(mode, "").is_none() {
        return;
    }
    if apply_ide(mode, true).is_err() {
        log("warn", "[Kiro IDE] Could not reconnect runtime endpoint");
    }
}

fn destination(mode: &str, requested: &str) -> Option<IdeDestination> {
    let conn = get_proxy_client_connection(TARGET)?;
    match (mode, conn) {
        ("local", ProxyClientConnection::Local) => {
            let cfg = get_proxy_config();
            let model = if !requested.is_empty() {
                requested.to_string()
            } else if !cfg.default_model.is_empty() {
                cfg.default_model.clone()
            } else {
                "auto".to_string()
            };
            let meta = get_proxy_models()
                .and_then(|c| c.models.into_iter().find(|m| m.model_id == model));
            Some(IdeDestination {
                key: cfg.api_key,
                protocol: "anthropic".to_string(),
                model,
                max_output: meta.as_ref().and_then(|m| m.max_output_tokens),
                context_window: meta.as_ref().and_then(|m| m.max_input_tokens),
                local: true,
                efforts: None,
            })
        }
        ("relay", ProxyClientConnection::Relay { provider_id }) => {
            let provider = get_relay_provider(&provider_id)?;
            let model = provider
                .models
                .iter()
                .find(|m| m.id == requested)
                .or_else(|| {
                    provider
                        .default_model
                        .as_deref()
                        .and_then(|dm| provider.models.iter().find(|m| m.id == dm))
                })
                .or_else(|| provider.models.first())?;
            let protocol = IDE_PROTOCOLS
                .iter()
                .find(|p| provider.protocols.iter().any(|x| x == **p))?;
            Some(IdeDestination {
                key: peek_relay_client_key(TARGET),
                protocol: (*protocol).to_string(),
                model: model.id.clone(),
                max_output: Some(model.max_output_tokens.unwrap_or(64_000)),
                context_window: Some(model.context_window.unwrap_or(200_000)),
                local: false,
                efforts: model.efforts.clone(),
            })
        }
        _ => None,
    }
}

fn catalog(mode: &str) -> Option<Value> {
    let conn = get_proxy_client_connection(TARGET)?;
    match (mode, conn) {
        ("local", ProxyClientConnection::Local) => {
            let models = get_proxy_models().map(|c| c.models).unwrap_or_default();
            cached_catalog(&models, &get_proxy_config().default_model)
        }
        ("relay", ProxyClientConnection::Relay { provider_id }) => {
            let provider = get_relay_provider(&provider_id)?;
            relay_catalog(&provider)
        }
        _ => None,
    }
}

fn empty_status(status: StatusCode) -> Response {
    Response::builder()
        .status(status)
        .body(Body::empty())
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

pub async fn handle_ide_http(mode: &str, req: Request) -> Response {
    let Some(port) = ide_port(mode) else {
        return empty_status(StatusCode::SERVICE_UNAVAILABLE);
    };
    let path = req.uri().path().to_string();
    if !path.starts_with(PREFIX) {
        return empty_status(StatusCode::NOT_FOUND);
    }
    let route = path.split('/').take(3).collect::<Vec<_>>().join("/");
    let base_endpoint = format!("http://127.0.0.1:{port}{route}");

    let Some(record) = saved() else {
        return empty_status(StatusCode::FORBIDDEN);
    };
    let is_control = record
        .snapshot
        .control
        .as_ref()
        .is_some_and(|c| c.applied.iter().any(|e| e.endpoint == base_endpoint));

    let active_entry = if is_control {
        record
            .snapshot
            .control
            .as_ref()
            .and_then(|c| c.applied.iter().find(|e| e.endpoint == base_endpoint))
    } else {
        record
            .snapshot
            .applied
            .iter()
            .find(|e| e.endpoint == base_endpoint)
    };
    let Some(entry) = active_entry else {
        return empty_status(StatusCode::FORBIDDEN);
    };

    let conn_matches = match (mode, get_proxy_client_connection(TARGET)) {
        ("local", Some(ProxyClientConnection::Local)) => true,
        ("relay", Some(ProxyClientConnection::Relay { .. })) => true,
        _ => false,
    };
    if !conn_matches {
        return empty_status(StatusCode::FORBIDDEN);
    }

    let mode_owned = mode.to_string();
    let mode_for_cat = mode_owned.clone();
    let mode_for_dest = mode_owned.clone();
    let region = entry.region.clone();
    let control_mode = is_control.then_some(mode);

    handle_ide_request(
        req,
        &route,
        &region,
        control_mode,
        port,
        move || catalog(&mode_for_cat),
        move |model| destination(&mode_for_dest, model),
    )
    .await
}
