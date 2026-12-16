use crate::types::{normalize_kiro_version, DEFAULT_AWS_SDK_VERSION, DEFAULT_KIRO_IDE_VERSION};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::util_child_env::apply_clean_env;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use regex::Regex;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
#[cfg(not(target_os = "windows"))]
use std::process::Command;
use std::sync::{OnceLock, RwLock};
use uuid::Uuid;

pub const KIRO_PORTAL_ORIGIN: &str = "https://app.kiro.dev";
pub const KIRO_PORTAL_BASE: &str = "https://app.kiro.dev/service/KiroWebPortalService/operation";
pub const KIRO_AUTH_BASE: &str = "https://prod.us-east-1.auth.desktop.kiro.dev";
pub const KIRO_START_URL: &str = "https://view.awsapps.com/start";

pub const KIRO_OIDC_SCOPES: &[&str] = &[
    "codewhisperer:completions",
    "codewhisperer:analysis",
    "codewhisperer:conversations",
    "codewhisperer:transformations",
    "codewhisperer:taskassist",
];

pub const AWS_SINGLE_ATTEMPT_HEADERS: &[(&str, &str)] = &[("amz-sdk-request", "attempt=1; max=1")];

static VERSIONS: OnceLock<RwLock<(String, String)>> = OnceLock::new();
static CACHED_MACHINE_ID: OnceLock<RwLock<Option<String>>> = OnceLock::new();
static OS_RELEASE: OnceLock<String> = OnceLock::new();

fn versions_lock() -> &'static RwLock<(String, String)> {
    VERSIONS.get_or_init(|| {
        RwLock::new((
            DEFAULT_KIRO_IDE_VERSION.to_string(),
            DEFAULT_AWS_SDK_VERSION.to_string(),
        ))
    })
}

fn machine_id_lock() -> &'static RwLock<Option<String>> {
    CACHED_MACHINE_ID.get_or_init(|| RwLock::new(None))
}

pub fn set_kiro_versions(ide_version: Option<&str>, sdk_version: Option<&str>) {
    let ide = normalize_kiro_version(ide_version, DEFAULT_KIRO_IDE_VERSION);
    let sdk = normalize_kiro_version(sdk_version, DEFAULT_AWS_SDK_VERSION);
    let mut g = versions_lock().write().unwrap();
    *g = (ide, sdk);
}

fn current_versions() -> (String, String) {
    versions_lock().read().unwrap().clone()
}

pub fn oidc_endpoint(region: &str) -> String {
    format!("https://oidc.{region}.amazonaws.com")
}

pub fn service_region(region: Option<&str>) -> &'static str {
    if region.unwrap_or("").starts_with("eu-") {
        "eu-central-1"
    } else {
        "us-east-1"
    }
}

pub fn q_endpoint(region: Option<&str>) -> String {
    format!("https://q.{}.amazonaws.com", service_region(region))
}

pub fn q_fallback_endpoint(region: Option<&str>) -> String {
    let alt = if service_region(region) == "eu-central-1" {
        "us-east-1"
    } else {
        "eu-central-1"
    };
    format!("https://q.{alt}.amazonaws.com")
}

pub fn code_whisperer_endpoint(region: Option<&str>) -> String {
    format!("https://codewhisperer.{}.amazonaws.com", service_region(region))
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

fn os_device_id() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("ioreg");
        cmd.args(["-rd1", "-c", "IOPlatformExpertDevice"]);
        apply_clean_env(&mut cmd);
        if let Ok(out) = cmd.output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                static RE: OnceLock<Regex> = OnceLock::new();
                let re = RE.get_or_init(|| {
                    Regex::new(r#""IOPlatformUUID"\s*=\s*"([^"]+)""#).unwrap()
                });
                if let Some(cap) = re.captures(&text) {
                    return Some(cap[1].to_lowercase());
                }
            }
        }
        None
    }

    #[cfg(target_os = "windows")]
    {
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;
        if let Ok(hklm) =
            RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey("SOFTWARE\\Microsoft\\Cryptography")
        {
            if let Ok(guid) = hklm.get_value::<String, _>("MachineGuid") {
                let trimmed = guid.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_lowercase());
                }
            }
        }
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let mut cmd = Command::new("REG");
        cmd.args([
            "QUERY",
            "HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Cryptography",
            "/v",
            "MachineGuid",
        ]);
        cmd.creation_flags(CREATE_NO_WINDOW);
        apply_clean_env(&mut cmd);
        if let Ok(out) = cmd.output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                static RE: OnceLock<Regex> = OnceLock::new();
                let re = RE.get_or_init(|| Regex::new(r"REG_SZ\s+(\S+)").unwrap());
                if let Some(cap) = re.captures(&text) {
                    return Some(cap[1].to_lowercase());
                }
            }
        }
        None
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        for file in ["/var/lib/dbus/machine-id", "/etc/machine-id"] {
            if let Ok(raw) = std::fs::read_to_string(file) {
                let line = raw.lines().next().unwrap_or("");
                let cleaned: String = line
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect::<String>()
                    .to_lowercase();
                if !cleaned.is_empty() {
                    return Some(cleaned);
                }
            }
        }
        None
    }
}

fn kiro_user_data_dir_for_fallback() -> PathBuf {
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

fn kiro_telemetry_machine_id() -> Option<String> {
    let file = kiro_user_data_dir_for_fallback()
        .join("User")
        .join("globalStorage")
        .join("storage.json");
    let raw = std::fs::read_to_string(file).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let id = val.get("telemetry.machineId")?.as_str()?;
    if id.len() == 64 && id.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(id.to_lowercase())
    } else {
        None
    }
}

fn host_name_fallback() -> String {
    if let Ok(h) = std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME")) {
        let trimmed = h.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(h) = std::fs::read_to_string("/etc/hostname") {
            let trimmed = h.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if let Ok(out) = Command::new("hostname").output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return s;
                }
            }
        }
    }
    "localhost".to_string()
}

pub fn kiro_machine_id() -> String {
    if let Some(cached) = machine_id_lock().read().unwrap().as_ref() {
        return cached.clone();
    }
    let computed = if let Some(dev_id) = os_device_id() {
        sha256_hex(&dev_id)
    } else if let Some(tele) = kiro_telemetry_machine_id() {
        tele
    } else {
        sha256_hex(&format!("kiro-manager-lite/{}", host_name_fallback()))
    };
    let mut g = machine_id_lock().write().unwrap();
    if let Some(existing) = g.as_ref() {
        return existing.clone();
    }
    *g = Some(computed.clone());
    computed
}

pub fn warm_kiro_machine_id() {
    if machine_id_lock().read().unwrap().is_some() {
        return;
    }
    std::thread::spawn(|| {
        if machine_id_lock().read().unwrap().is_some() {
            return;
        }
        if let Some(dev_id) = os_device_id() {
            let hashed = sha256_hex(&dev_id);
            let mut g = machine_id_lock().write().unwrap();
            if g.is_none() {
                *g = Some(hashed);
            }
        }
    });
}

fn ua_os() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "win32"
    }
    #[cfg(target_os = "macos")]
    {
        "macos"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "linux"
    }
}

fn os_release() -> &'static str {
    OS_RELEASE.get_or_init(|| {
        #[cfg(not(target_os = "windows"))]
        {
            if let Ok(out) = Command::new("uname").arg("-r").output() {
                if out.status.success() {
                    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !s.is_empty() {
                        return s;
                    }
                }
            }
            "24.0.0".to_string()
        }
        #[cfg(target_os = "windows")]
        {
            use winreg::enums::HKEY_LOCAL_MACHINE;
            use winreg::RegKey;
            if let Ok(cv) = RegKey::predef(HKEY_LOCAL_MACHINE)
                .open_subkey("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion")
            {
                let build: String = cv.get_value("CurrentBuildNumber").unwrap_or_default();
                if !build.is_empty() {
                    return format!("10.0.{build}");
                }
            }
            "10.0.22631".to_string()
        }
    })
}

fn kiro_ide_tag() -> String {
    let (ide, _) = current_versions();
    format!("KiroIDE-{ide}-{}", kiro_machine_id())
}

pub fn kiro_user_agent() -> String {
    let (_, sdk) = current_versions();
    let tag = kiro_ide_tag();
    let os = ua_os();
    let rel = os_release();
    format!(
        "aws-sdk-js/{sdk} ua/2.1 os/{os}#{rel} lang/js md/nodejs#22.14.0 api/codewhispererstreaming#{sdk} m/E {tag}"
    )
}

pub fn kiro_amz_user_agent() -> String {
    let (_, sdk) = current_versions();
    format!("aws-sdk-js/{sdk} {}", kiro_ide_tag())
}

pub fn aws_invocation_id() -> String {
    Uuid::new_v4().to_string()
}
