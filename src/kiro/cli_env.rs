use crate::logging::log;
use crate::store::{
    get_kiro_cli_env_backup, set_kiro_cli_env_backup, KiroCliEnvBackup, KiroCliEnvFileRecord,
};
use crate::types::KiroCliEnvStatus;
use crate::utils::now_ms;
#[cfg(target_os = "windows")]
use crate::util_child_env::apply_clean_env;
#[cfg(not(target_os = "windows"))]
use crate::utils::read_text_if_exists;
#[cfg(not(target_os = "windows"))]
use regex::Regex;
#[cfg(not(target_os = "windows"))]
use std::collections::HashMap;
#[cfg(not(target_os = "windows"))]
use std::path::PathBuf;
#[cfg(not(target_os = "windows"))]
use std::sync::OnceLock;

const VAR: &str = "KIRO_API_KEY";
#[cfg(not(target_os = "windows"))]
const BEGIN: &str = "# >>> Kiro Manager Lite: KIRO_API_KEY >>>";
#[cfg(not(target_os = "windows"))]
const END: &str = "# <<< Kiro Manager Lite: KIRO_API_KEY <<<";

#[cfg(not(target_os = "windows"))]
fn fish_file() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join("fish")
        .join("conf.d")
        .join("kiro-manager-lite.fish")
}

fn assert_key(key: &str) -> Result<String, String> {
    let value = key.trim();
    let valid_len = (8..=512).contains(&value.len());
    let valid_chars = value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    if !valid_len || !valid_chars {
        return Err("API Key 格式不对，没有写入".to_string());
    }
    Ok(value.to_string())
}

#[cfg(not(target_os = "windows"))]
fn unix_rc_files() -> Vec<PathBuf> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let zshrc = std::env::var_os("ZDOTDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.clone())
        .join(".zshrc");
    let candidates = [
        zshrc.clone(),
        home.join(".bashrc"),
        home.join(".bash_profile"),
        home.join(".profile"),
    ];
    let existing: Vec<PathBuf> = candidates.into_iter().filter(|p| p.exists()).collect();
    if !existing.is_empty() {
        return existing;
    }
    let shell_env = std::env::var("SHELL").unwrap_or_default();
    let shell = std::path::Path::new(&shell_env)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if shell == "zsh" {
        return vec![zshrc];
    }
    if shell == "bash" {
        #[cfg(target_os = "macos")]
        return vec![home.join(".bash_profile")];
        #[cfg(not(target_os = "macos"))]
        return vec![home.join(".bashrc")];
    }
    vec![home.join(".profile")]
}

#[cfg(not(target_os = "windows"))]
fn strip_block(content: &str) -> String {
    let Some(start) = content.find(BEGIN) else {
        return content.to_string();
    };
    let Some(rel_end) = content[start..].find(END) else {
        return content.to_string();
    };
    let end_at = start + rel_end + END.len();
    let before = content[..start].trim_end_matches('\n');
    let before_nl = if before.is_empty() {
        String::new()
    } else {
        format!("{before}\n")
    };
    let after = content[end_at..].trim_start_matches('\n');
    let joined = format!("{before_nl}{after}");
    if joined.trim().is_empty() {
        String::new()
    } else {
        joined
    }
}

#[cfg(not(target_os = "windows"))]
fn read_block_value(content: &str) -> Option<String> {
    let start = content.find(BEGIN)?;
    let block = match content[start..].find(END) {
        Some(rel) => &content[start..=start + rel],
        None => &content[start..],
    };
    static EXPORT_RE: OnceLock<Regex> = OnceLock::new();
    let re = EXPORT_RE.get_or_init(|| Regex::new(r"export KIRO_API_KEY='([^']*)'").unwrap());
    re.captures(block).map(|c| c[1].to_string())
}

#[cfg(not(target_os = "windows"))]
async fn write_unix(key: &str) -> Result<Vec<KiroCliEnvFileRecord>, String> {
    let mut files = Vec::new();
    let block = format!("{BEGIN}\nexport {VAR}='{key}'\n{END}\n");
    let previous = get_kiro_cli_env_backup()
        .map(|b| b.files)
        .unwrap_or_default();

    for file in unix_rc_files() {
        let existed = file.exists();
        let content = if existed {
            tokio::fs::read_to_string(&file)
                .await
                .map_err(|e| e.to_string())?
        } else {
            String::new()
        };
        let base = strip_block(&content);
        let next = if base.is_empty() {
            block.clone()
        } else {
            format!("{}\n{block}", base.trim_end_matches('\n'))
        };
        tokio::fs::write(&file, next.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let path_str = file.to_string_lossy().into_owned();
        let created_before = previous
            .iter()
            .find(|f| f.path == path_str)
            .map(|f| f.created);
        files.push(KiroCliEnvFileRecord {
            path: path_str,
            created: created_before.unwrap_or(!existed),
        });
    }

    let fish = fish_file();
    if let Some(fish_parent_parent) = fish.parent().and_then(|p| p.parent()) {
        if fish_parent_parent.exists() {
            if let Some(parent) = fish.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            let fish_content = format!("{BEGIN}\nset -gx {VAR} '{key}'\n{END}\n");
            tokio::fs::write(&fish, fish_content.as_bytes())
                .await
                .map_err(|e| e.to_string())?;
            files.push(KiroCliEnvFileRecord {
                path: fish.to_string_lossy().into_owned(),
                created: true,
            });
        }
    }

    Ok(files)
}

#[cfg(not(target_os = "windows"))]
async fn remove_unix(files: &[KiroCliEnvFileRecord]) -> Result<(), String> {
    let mut targets: HashMap<PathBuf, bool> = HashMap::new();
    for f in files {
        targets.insert(PathBuf::from(&f.path), f.created);
    }
    let fish = fish_file();
    for f in unix_rc_files().into_iter().chain(std::iter::once(fish.clone())) {
        targets.entry(f).or_insert(false);
    }

    for (file, created) in targets {
        if !file.exists() {
            continue;
        }
        let content = tokio::fs::read_to_string(&file)
            .await
            .map_err(|e| e.to_string())?;
        if !content.contains(BEGIN) {
            continue;
        }
        let next = strip_block(&content);
        if next.trim().is_empty() && (created || file == fish) {
            let _ = tokio::fs::remove_file(&file).await;
        } else {
            tokio::fs::write(&file, next.as_bytes())
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
async fn read_unix() -> (Option<String>, Vec<String>) {
    let mut value: Option<String> = None;
    let mut locations = Vec::new();
    let fish = fish_file();

    static FISH_RE: OnceLock<Regex> = OnceLock::new();
    let fish_re = FISH_RE.get_or_init(|| Regex::new(r"set -gx KIRO_API_KEY '([^']*)'").unwrap());

    for file in unix_rc_files().into_iter().chain(std::iter::once(fish)) {
        if !file.exists() {
            continue;
        }
        let content = read_text_if_exists(&file).await.ok().flatten().unwrap_or_default();
        if !content.contains(BEGIN) {
            continue;
        }
        locations.push(file.to_string_lossy().into_owned());
        if value.is_none() {
            value = read_block_value(&content).or_else(|| {
                fish_re
                    .captures(&content)
                    .map(|c| c[1].to_string())
                    .filter(|s| !s.is_empty())
            });
        }
    }
    (value, locations)
}

#[cfg(target_os = "windows")]
async fn powershell(script: &str, value: Option<&str>) -> Result<String, String> {
    use base64::Engine;
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let utf16: Vec<u8> = script
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
    let val_owned = value.map(ToString::to_string);

    let fut = tokio::task::spawn_blocking(move || {
        let mut cmd = std::process::Command::new("powershell.exe");
        cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded]);
        cmd.creation_flags(CREATE_NO_WINDOW);
        apply_clean_env(&mut cmd);
        if let Some(v) = val_owned {
            cmd.env("KML_VALUE", v);
        }
        match cmd.output() {
            Ok(out) => {
                if out.status.success() {
                    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
                } else {
                    let err = String::from_utf8_lossy(&out.stderr);
                    Err(crate::utils::truncate_chars(&err, 300))
                }
            }
            Err(e) => Err(crate::utils::truncate_chars(&e.to_string(), 300)),
        }
    });

    match tokio::time::timeout(std::time::Duration::from_secs(30), fut).await {
        Ok(Ok(res)) => res,
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("PowerShell 执行超时".to_string()),
    }
}

#[cfg(target_os = "windows")]
async fn read_windows() -> Result<Option<String>, String> {
    let out = powershell(
        &format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8; [Environment]::GetEnvironmentVariable('{VAR}', 'User')"),
        None,
    )
    .await?;
    let trimmed = out.trim().to_string();
    Ok(if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    })
}

#[cfg(target_os = "windows")]
async fn set_windows(value: Option<&str>) -> Result<(), String> {
    let script = match value {
        None => format!("[Environment]::SetEnvironmentVariable('{VAR}', $null, 'User')"),
        Some(_) => format!("[Environment]::SetEnvironmentVariable('{VAR}', $env:KML_VALUE, 'User')"),
    };
    powershell(&script, value).await.map(|_| ())
}

pub async fn kiro_cli_env_status() -> KiroCliEnvStatus {
    #[cfg(target_os = "windows")]
    {
        let value = read_windows().await.ok().flatten();
        let locations = if value.is_some() {
            vec!["Windows 用户环境变量（PowerShell / cmd 通用）".to_string()]
        } else {
            Vec::new()
        };
        let managed = get_kiro_cli_env_backup().is_some() && value.is_some();
        KiroCliEnvStatus {
            value,
            locations,
            managed,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let (value, locations) = read_unix().await;
        let managed = !locations.is_empty();
        KiroCliEnvStatus {
            value,
            locations,
            managed,
        }
    }
}

pub async fn write_kiro_cli_env(raw_key: &str) -> Result<KiroCliEnvStatus, String> {
    let key = assert_key(raw_key)?;
    let backup = get_kiro_cli_env_backup();

    #[cfg(target_os = "windows")]
    {
        let original = match backup {
            Some(b) => b.previous_windows_value,
            None => read_windows().await.ok().flatten(),
        };
        set_windows(Some(&key)).await?;
        set_kiro_cli_env_backup(Some(KiroCliEnvBackup {
            written_at: now_ms(),
            files: Vec::new(),
            previous_windows_value: original,
        }));
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = backup;
        let files = write_unix(&key).await?;
        set_kiro_cli_env_backup(Some(KiroCliEnvBackup {
            written_at: now_ms(),
            files,
            previous_windows_value: None,
        }));
    }

    log("info", &format!("[KiroCLI] 已写入 {VAR}"));
    Ok(kiro_cli_env_status().await)
}

pub async fn remove_kiro_cli_env() -> Result<KiroCliEnvStatus, String> {
    let backup = get_kiro_cli_env_backup();
    #[cfg(target_os = "windows")]
    {
        if let Some(ref b) = backup {
            set_windows(b.previous_windows_value.as_deref()).await?;
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let files = backup.map(|b| b.files).unwrap_or_default();
        remove_unix(&files).await?;
    }
    set_kiro_cli_env_backup(None);
    log("info", &format!("[KiroCLI] 已移除 {VAR}"));
    Ok(kiro_cli_env_status().await)
}

pub fn kiro_cli_env_written() -> bool {
    get_kiro_cli_env_backup().is_some()
}
