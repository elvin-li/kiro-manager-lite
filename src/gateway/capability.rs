use crate::logging::log;
use crate::types::KiroCapability;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;
use tokio::io::AsyncReadExt;

/// Presence of this marker in kiro-agent's extension.js confirms the IDE reads
/// `codewhisperer.config.krsEndpoints` / `cpsEndpoints`.
const CAPABILITY_MARKER: &[u8] = b"krsEndpoints";

static CAPABILITY_CACHE: OnceLock<Mutex<Option<(String, KiroCapability)>>> = OnceLock::new();

fn cache_lock() -> &'static Mutex<Option<(String, KiroCapability)>> {
    CAPABILITY_CACHE.get_or_init(|| Mutex::new(None))
}

fn app_root_candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let mut out = vec![PathBuf::from("/Applications/Kiro.app/Contents/Resources/app")];
        if let Some(home) = dirs::home_dir() {
            out.push(
                home.join("Applications")
                    .join("Kiro.app")
                    .join("Contents")
                    .join("Resources")
                    .join("app"),
            );
        }
        return out;
    }

    #[cfg(target_os = "windows")]
    {
        let home = dirs::home_dir().unwrap_or_default();
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        let program_files = std::env::var_os("ProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
        let program_files_x86 = std::env::var_os("ProgramFiles(x86)")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
        return vec![
            local_app_data
                .join("Programs")
                .join("kiro")
                .join("resources")
                .join("app"),
            local_app_data
                .join("Programs")
                .join("Kiro")
                .join("resources")
                .join("app"),
            program_files.join("Kiro").join("resources").join("app"),
            program_files_x86.join("Kiro").join("resources").join("app"),
        ];
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        vec![
            PathBuf::from("/opt/Kiro/resources/app"),
            PathBuf::from("/opt/kiro/resources/app"),
            PathBuf::from("/usr/share/kiro/resources/app"),
            PathBuf::from("/usr/lib/kiro/resources/app"),
        ]
    }
}

fn find_app_root() -> Option<PathBuf> {
    app_root_candidates()
        .into_iter()
        .find(|dir| dir.join("product.json").exists())
}

async fn read_json(file: &Path) -> Option<Value> {
    let raw = tokio::fs::read_to_string(file).await.ok()?;
    let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str::<Value>(clean).ok()
}

fn bytes_contains(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    let first = needle[0];
    let mut i = 0;
    let limit = haystack.len() - needle.len();
    while i <= limit {
        if let Some(rel) = haystack[i..=limit].iter().position(|&b| b == first) {
            let pos = i + rel;
            if &haystack[pos..pos + needle.len()] == needle {
                return true;
            }
            i = pos + 1;
        } else {
            break;
        }
    }
    false
}

/// Stream-scan extension.js without loading the entire 40MB+ bundle into memory.
async fn file_contains(file: &Path, marker: &[u8]) -> bool {
    let Ok(mut f) = tokio::fs::File::open(file).await else {
        return false;
    };
    let tail_keep = marker.len().saturating_sub(1);
    let mut chunk = vec![0u8; 1 << 20];
    let mut buf: Vec<u8> = Vec::with_capacity((1 << 20) + tail_keep);
    let mut tail: Vec<u8> = Vec::with_capacity(tail_keep);

    loop {
        let Ok(n) = f.read(&mut chunk).await else {
            return false;
        };
        if n == 0 {
            return false;
        }
        buf.clear();
        buf.extend_from_slice(&tail);
        buf.extend_from_slice(&chunk[..n]);
        if bytes_contains(&buf, marker) {
            return true;
        }
        tail.clear();
        if tail_keep > 0 {
            let start = buf.len().saturating_sub(tail_keep);
            tail.extend_from_slice(&buf[start..]);
        }
    }
}

async fn extension_stamp(file: &Path) -> String {
    let Ok(meta) = tokio::fs::metadata(file).await else {
        return "missing".to_string();
    };
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{}:{mtime_ms}", meta.len())
}

/// Probe whether the locally installed Kiro IDE supports API Key gateway overrides.
/// Returns `supports_key_gateway: true` when the installation or extension file
/// cannot be located so unknown layouts are not falsely blocked.
pub async fn detect_kiro_capability(force: bool) -> KiroCapability {
    let Some(app_root) = find_app_root() else {
        return KiroCapability {
            app_root: None,
            version: None,
            agent_version: None,
            supports_key_gateway: true,
            reason: Some("未找到 Kiro 安装目录，跳过版本能力检查".to_string()),
        };
    };

    let extension_file = app_root
        .join("extensions")
        .join("kiro.kiro-agent")
        .join("dist")
        .join("extension.js");
    let stamp = extension_stamp(&extension_file).await;
    let key = format!("{}|{stamp}", app_root.display());

    if !force {
        if let Some((cached_key, cached_val)) = cache_lock().lock().unwrap().as_ref() {
            if cached_key == &key {
                return cached_val.clone();
            }
        }
    }

    let product = read_json(&app_root.join("product.json")).await;
    let agent = read_json(
        &app_root
            .join("extensions")
            .join("kiro.kiro-agent")
            .join("package.json"),
    )
    .await;

    let version = product
        .as_ref()
        .and_then(|v| v.get("version"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let agent_version = agent
        .as_ref()
        .and_then(|v| v.get("version"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let app_root_str = app_root.to_string_lossy().into_owned();
    let result = if stamp == "missing" {
        KiroCapability {
            app_root: Some(app_root_str),
            version: version.clone(),
            agent_version: agent_version.clone(),
            supports_key_gateway: true,
            reason: Some("未找到 kiro-agent 扩展文件，跳过版本能力检查".to_string()),
        }
    } else {
        let supported = file_contains(&extension_file, CAPABILITY_MARKER).await;
        let ver_suffix = version
            .as_deref()
            .map(|v| format!(" {v}"))
            .unwrap_or_default();
        KiroCapability {
            app_root: Some(app_root_str),
            version: version.clone(),
            agent_version: agent_version.clone(),
            supports_key_gateway: supported,
            reason: if supported {
                None
            } else {
                Some(format!(
                    "当前 Kiro{ver_suffix} 不读取 krsEndpoints / cpsEndpoints 端点覆盖"
                ))
            },
        }
    };

    *cache_lock().lock().unwrap() = Some((key, result.clone()));

    let level = if result.supports_key_gateway {
        "info"
    } else {
        "warn"
    };
    let reason_part = result
        .reason
        .as_deref()
        .map(|r| format!(" ({r})"))
        .unwrap_or_default();
    log(
        level,
        &format!(
            "[KiroCapability] version={} agent={} 支持网关={}{}",
            version.as_deref().unwrap_or("未知"),
            agent_version.as_deref().unwrap_or("未知"),
            result.supports_key_gateway,
            reason_part
        ),
    );

    result
}

/// Hard gate before enabling the gateway so incompatible Kiro versions fail fast.
pub async fn assert_key_gateway_supported() -> Result<(), String> {
    let cap = detect_kiro_capability(false).await;
    if cap.supports_key_gateway {
        return Ok(());
    }
    let label = cap
        .version
        .map(|v| format!("Kiro {v}"))
        .unwrap_or_else(|| "当前 Kiro 版本".to_string());
    Err(format!(
        "检测到 {label}，当前版本不支持本地网关。请升级 Kiro 到 0.12.xxx 及以上版本后再使用。"
    ))
}
