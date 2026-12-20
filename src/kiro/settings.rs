pub use crate::types::EndpointSnapshot;
use crate::types::{EndpointEntry, KeyGatewayConflict};
use crate::utils::{write_file_atomic, write_file_atomic_sync};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use url::Url;

const KRS_KEY: &str = "codewhisperer.config.krsEndpoints";
const CPS_KEY: &str = "codewhisperer.config.cpsEndpoints";
const REDIRECT_REGIONS: &[&str] = &["us-east-1", "eu-central-1"];

pub fn kiro_user_data_dir() -> PathBuf {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    #[cfg(target_os = "macos")]
    {
        home.join("Library")
            .join("Application Support")
            .join("Kiro")
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("Kiro")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("Kiro")
    }
}

pub fn kiro_settings_path() -> PathBuf {
    let base = kiro_user_data_dir().join("User");
    let default_path = base.join("settings.json");
    if default_path.exists() {
        return default_path;
    }

    let profiles_dir = base.join("profiles");
    if profiles_dir.exists() {
        if let Ok(entries) = std::fs::read_dir(&profiles_dir) {
            for entry in entries.flatten() {
                let p = entry.path().join("settings.json");
                if p.exists() {
                    return p;
                }
            }
        }
    }
    default_path
}

pub fn is_kiro_installed() -> bool {
    kiro_user_data_dir().exists()
}

fn endpoint_override(port: u16, active_region: &str) -> Vec<EndpointEntry> {
    let mut seen = HashSet::new();
    let mut regions = Vec::new();
    for r in std::iter::once(active_region).chain(REDIRECT_REGIONS.iter().copied()) {
        let trimmed = r.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            regions.push(trimmed.to_string());
        }
    }
    regions
        .into_iter()
        .map(|region| EndpointEntry {
            region,
            endpoint: format!("http://127.0.0.1:{port}"),
        })
        .collect()
}

fn strip_jsonc_comments_and_trailing_commas(raw: &str) -> String {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut no_comments = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_string = false;

    while i < len {
        let c = chars[i];
        if in_string {
            no_comments.push(c);
            if c == '\\' && i + 1 < len {
                no_comments.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if c == '"' {
            in_string = true;
            no_comments.push(c);
            i += 1;
            continue;
        }

        if c == '/' && i + 1 < len && chars[i + 1] == '/' {
            i += 2;
            while i < len && chars[i] != '\n' && chars[i] != '\r' {
                i += 1;
            }
            continue;
        }

        if c == '/' && i + 1 < len && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < len && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            if i + 1 < len {
                i += 2;
            } else {
                i = len;
            }
            continue;
        }

        no_comments.push(c);
        i += 1;
    }

    // Strip trailing commas before '}' or ']'
    let nc: Vec<char> = no_comments.chars().collect();
    let nlen = nc.len();
    let mut out = String::with_capacity(no_comments.len());
    let mut j = 0;
    in_string = false;
    while j < nlen {
        let c = nc[j];
        if in_string {
            out.push(c);
            if c == '\\' && j + 1 < nlen {
                out.push(nc[j + 1]);
                j += 2;
                continue;
            }
            if c == '"' {
                in_string = false;
            }
            j += 1;
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            j += 1;
            continue;
        }
        if c == ',' {
            let mut k = j + 1;
            while k < nlen && nc[k].is_whitespace() {
                k += 1;
            }
            if k < nlen && (nc[k] == '}' || nc[k] == ']') {
                j += 1;
                continue;
            }
        }
        out.push(c);
        j += 1;
    }
    out
}

pub fn parse_jsonc(raw: &str) -> Result<Map<String, Value>, String> {
    let cleaned = strip_jsonc_comments_and_trailing_commas(raw);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return Ok(Map::new());
    }
    let val: Value = serde_json::from_str(trimmed).map_err(|e| e.to_string())?;
    match val {
        Value::Object(map) => Ok(map),
        _ => Ok(Map::new()),
    }
}

async fn read_settings_file(file: &Path) -> Map<String, Value> {
    match tokio::fs::read_to_string(file).await {
        Ok(raw) => parse_jsonc(&raw).unwrap_or_default(),
        Err(_) => Map::new(),
    }
}

async fn write_settings_file(file: &Path, obj: &Map<String, Value>) -> Result<(), String> {
    if let Some(parent) = file.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| e.to_string())?;
    }
    let backup = PathBuf::from(format!("{}.kiro-manager.bak", file.display()));
    if file.exists() && !backup.exists() {
        let _ = tokio::fs::copy(file, &backup).await;
    }
    let mut text = serde_json::to_string_pretty(obj).map_err(|e| e.to_string())?;
    text.push('\n');
    write_file_atomic(file, text.as_bytes(), None)
        .await
        .map_err(|e| e.to_string())
}

pub async fn read_kiro_settings_object(file: Option<&Path>) -> Map<String, Value> {
    let default_path;
    let target = match file {
        Some(p) => p,
        None => {
            default_path = kiro_settings_path();
            &default_path
        }
    };
    read_settings_file(target).await
}

pub async fn write_kiro_settings_object(
    obj: &Map<String, Value>,
    file: Option<&Path>,
) -> Result<(), String> {
    let default_path;
    let target = match file {
        Some(p) => p,
        None => {
            default_path = kiro_settings_path();
            &default_path
        }
    };
    write_settings_file(target, obj).await
}

fn normalize_list(value: Option<&Value>) -> Vec<EndpointEntry> {
    let Some(arr) = value.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut list: Vec<EndpointEntry> = arr
        .iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            let region = obj
                .get("region")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let endpoint = obj
                .get("endpoint")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .trim_end_matches('/')
                .to_string();
            if region.is_empty() || endpoint.is_empty() {
                None
            } else {
                Some(EndpointEntry { region, endpoint })
            }
        })
        .collect();
    list.sort_by(|a, b| a.region.cmp(&b.region).then(a.endpoint.cmp(&b.endpoint)));
    list
}

fn lists_equal(raw: Option<&Value>, expected: &[EndpointEntry]) -> bool {
    let a = normalize_list(raw);
    let mut b = expected.to_vec();
    for item in &mut b {
        item.region = item.region.trim().to_string();
        item.endpoint = item.endpoint.trim().trim_end_matches('/').to_string();
    }
    b.retain(|e| !e.region.is_empty() && !e.endpoint.is_empty());
    b.sort_by(|x, y| x.region.cmp(&y.region).then(x.endpoint.cmp(&y.endpoint)));
    a == b
}

pub fn is_local_endpoint(endpoint: &str) -> bool {
    let Ok(u) = Url::parse(endpoint.trim()) else {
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

fn endpoint_port(endpoint: &str) -> Option<u16> {
    let u = Url::parse(endpoint).ok()?;
    u.port().or_else(|| match u.scheme() {
        "https" => Some(443),
        "http" => Some(80),
        _ => None,
    })
}

fn without_local_entries(list: Vec<EndpointEntry>) -> Vec<EndpointEntry> {
    list.into_iter()
        .filter(|e| !is_local_endpoint(&e.endpoint))
        .collect()
}

pub async fn endpoint_conflict(
    krs_port: u16,
    cps_port: u16,
    active_region: &str,
) -> Option<KeyGatewayConflict> {
    let obj = read_settings_file(&kiro_settings_path()).await;
    let expected_krs = endpoint_override(krs_port, active_region);
    let expected_cps = endpoint_override(cps_port, active_region);
    let local: Vec<EndpointEntry> = normalize_list(obj.get(KRS_KEY))
        .into_iter()
        .chain(normalize_list(obj.get(CPS_KEY)))
        .filter(|e| is_local_endpoint(&e.endpoint))
        .collect();
    if local.is_empty() {
        return None;
    }
    if lists_equal(obj.get(KRS_KEY), &expected_krs) && lists_equal(obj.get(CPS_KEY), &expected_cps)
    {
        return None;
    }

    let mut endpoints = Vec::new();
    for entry in local {
        if !endpoints.contains(&entry.endpoint) {
            endpoints.push(entry.endpoint);
        }
    }
    let mut ports = Vec::new();
    for ep in &endpoints {
        if let Some(p) = endpoint_port(ep) {
            if !ports.contains(&p) {
                ports.push(p);
            }
        }
    }

    Some(KeyGatewayConflict {
        message: format!(
            "Kiro IDE 已被其它本地网关接管（{}）。请先关闭其它本地网关或同类工具。",
            endpoints.join("、")
        ),
        endpoints,
        ports,
    })
}

#[derive(Debug, Clone)]
pub struct ApplyOverrideResult {
    pub changed: bool,
    pub settings_path: String,
    pub original: EndpointSnapshot,
}

pub async fn apply_endpoint_override(
    krs_port: u16,
    cps_port: u16,
    active_region: &str,
) -> Result<ApplyOverrideResult, String> {
    let file = kiro_settings_path();
    let settings_path = file.to_string_lossy().into_owned();
    let mut obj = read_settings_file(&file).await;
    let original = EndpointSnapshot {
        krs: without_local_entries(normalize_list(obj.get(KRS_KEY))),
        cps: without_local_entries(normalize_list(obj.get(CPS_KEY))),
    };
    let krs_expected = endpoint_override(krs_port, active_region);
    let cps_expected = endpoint_override(cps_port, active_region);

    if lists_equal(obj.get(KRS_KEY), &krs_expected)
        && lists_equal(obj.get(CPS_KEY), &cps_expected)
    {
        return Ok(ApplyOverrideResult {
            changed: false,
            settings_path,
            original,
        });
    }

    obj.insert(
        KRS_KEY.to_string(),
        serde_json::to_value(&krs_expected).map_err(|e| e.to_string())?,
    );
    obj.insert(
        CPS_KEY.to_string(),
        serde_json::to_value(&cps_expected).map_err(|e| e.to_string())?,
    );
    write_settings_file(&file, &obj).await?;

    let mut read_back = read_settings_file(&file).await;
    if !lists_equal(read_back.get(KRS_KEY), &krs_expected)
        || !lists_equal(read_back.get(CPS_KEY), &cps_expected)
    {
        if let Ok(v) = serde_json::to_value(&original.krs) {
            read_back.insert(KRS_KEY.to_string(), v);
        }
        if let Ok(v) = serde_json::to_value(&original.cps) {
            read_back.insert(CPS_KEY.to_string(), v);
        }
        let _ = write_settings_file(&file, &read_back).await;
        return Err(format!("Kiro 端点写入后校验失败，已恢复原配置：{settings_path}"));
    }

    Ok(ApplyOverrideResult {
        changed: true,
        settings_path,
        original,
    })
}

#[derive(Debug, Clone)]
pub struct RestoreOverrideResult {
    pub changed: bool,
    pub settings_path: String,
}

pub async fn restore_endpoint_override(
    original: &EndpointSnapshot,
    file: Option<&str>,
) -> Result<RestoreOverrideResult, String> {
    let target = file
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(kiro_settings_path);
    let orig = original;
    let settings_path = target.to_string_lossy().into_owned();
    let mut obj = read_settings_file(&target).await;
    if lists_equal(obj.get(KRS_KEY), &orig.krs) && lists_equal(obj.get(CPS_KEY), &orig.cps) {
        return Ok(RestoreOverrideResult {
            changed: false,
            settings_path,
        });
    }
    obj.insert(
        KRS_KEY.to_string(),
        serde_json::to_value(&orig.krs).map_err(|e| e.to_string())?,
    );
    obj.insert(
        CPS_KEY.to_string(),
        serde_json::to_value(&orig.cps).map_err(|e| e.to_string())?,
    );
    write_settings_file(&target, &obj).await?;
    Ok(RestoreOverrideResult {
        changed: true,
        settings_path,
    })
}

pub fn restore_endpoint_override_sync(original: &EndpointSnapshot, file: Option<&str>) {
    let target = file
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(kiro_settings_path);
    let orig = original;
    let raw = if target.exists() {
        std::fs::read_to_string(&target).unwrap_or_else(|_| "{}".to_string())
    } else {
        "{}".to_string()
    };
    let Ok(mut obj) = parse_jsonc(&raw) else {
        return;
    };
    if let Ok(v) = serde_json::to_value(&orig.krs) {
        obj.insert(KRS_KEY.to_string(), v);
    }
    if let Ok(v) = serde_json::to_value(&orig.cps) {
        obj.insert(CPS_KEY.to_string(), v);
    }
    if let Ok(mut text) = serde_json::to_string_pretty(&obj) {
        text.push('\n');
        let _ = write_file_atomic_sync(&target, text.as_bytes());
    }
}

pub async fn is_endpoint_bound(krs_port: u16, cps_port: u16, active_region: &str) -> bool {
    let obj = read_settings_file(&kiro_settings_path()).await;
    lists_equal(obj.get(KRS_KEY), &endpoint_override(krs_port, active_region))
        && lists_equal(obj.get(CPS_KEY), &endpoint_override(cps_port, active_region))
}

pub fn watch_endpoint_override(
    krs_port: u16,
    cps_port: u16,
    get_region: Arc<dyn Fn() -> String + Send + Sync>,
    on_repair: Arc<dyn Fn(String) + Send + Sync>,
    on_error: Arc<dyn Fn(String) + Send + Sync>,
) -> Box<dyn FnOnce() + Send> {
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let file = kiro_settings_path();

    tokio::spawn(async move {
        let mut last_sig: Option<(bool, Option<std::time::SystemTime>, u64)> =
            file_signature(&file).await;
        let mut ticker = tokio::time::interval(std::time::Duration::from_millis(800));
        loop {
            tokio::select! {
                _ = token.cancelled() => break,
                _ = ticker.tick() => {
                    let sig = file_signature(&file).await;
                    if sig == last_sig {
                        continue;
                    }
                    last_sig = sig;
                    tokio::select! {
                        _ = token.cancelled() => break,
                        _ = tokio::time::sleep(std::time::Duration::from_millis(400)) => {}
                    }
                    let active_region = get_region();
                    if is_endpoint_bound(krs_port, cps_port, &active_region).await {
                        last_sig = file_signature(&file).await;
                        continue;
                    }
                    if token.is_cancelled() {
                        break;
                    }
                    match apply_endpoint_override(krs_port, cps_port, &active_region).await {
                        Ok(applied) => {
                            last_sig = file_signature(&file).await;
                            if applied.changed {
                                on_repair(applied.settings_path);
                            }
                        }
                        Err(e) => on_error(e),
                    }
                }
            }
        }
    });

    Box::new(move || cancel.cancel())
}

async fn file_signature(path: &Path) -> Option<(bool, Option<std::time::SystemTime>, u64)> {
    match tokio::fs::metadata(path).await {
        Ok(meta) => Some((true, meta.modified().ok(), meta.len())),
        Err(_) => Some((false, None, 0)),
    }
}
