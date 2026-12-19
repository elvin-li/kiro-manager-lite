use crate::logging::log;
use crate::store::{
    get_kiro_cli_env_backup, set_kiro_cli_env_backup, KiroCliEnvBackup, KiroCliEnvFileRecord,
};
use crate::types::KiroCliEnvStatus;
use crate::utils::now_ms;
#[cfg(target_os = "windows")]
use crate::util_child_env::apply_clean_env;
#[cfg(not(target_os = "windows"))]
use regex::Regex;
#[cfg(not(target_os = "windows"))]
use std::collections::HashSet;
#[cfg(not(target_os = "windows"))]
use std::io::{Read, Seek, SeekFrom, Write};
#[cfg(not(target_os = "windows"))]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
#[cfg(not(target_os = "windows"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "windows"))]
use std::sync::OnceLock;

const VAR: &str = "KIRO_API_KEY";
#[cfg(not(target_os = "windows"))]
const BEGIN: &str = "# >>> Kiro Manager Lite: KIRO_API_KEY >>>";
#[cfg(not(target_os = "windows"))]
const END: &str = "# <<< Kiro Manager Lite: KIRO_API_KEY <<<";
#[cfg(not(target_os = "windows"))]
const MAX_RC_BYTES: u64 = 2 * 1024 * 1024;
#[cfg(not(target_os = "windows"))]
const OPEN_FLAGS: i32 = libc::O_NOFOLLOW | libc::O_NONBLOCK;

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
fn unix_rc_files() -> Result<Vec<PathBuf>, String> {
    let home = dirs::home_dir().ok_or_else(|| "无法确定用户主目录，没有修改".to_string())?;
    if !home.is_absolute() {
        return Err("CLI 环境变量配置路径异常，已中止修改".to_string());
    }
    let zdotdir = std::env::var_os("ZDOTDIR").map(PathBuf::from);
    if let Some(ref dir) = zdotdir {
        if !dir.is_absolute() {
            return Err("ZDOTDIR 不是绝对路径，已中止修改".to_string());
        }
    }
    let zshrc = zdotdir.unwrap_or_else(|| home.clone()).join(".zshrc");
    let candidates = [
        zshrc.clone(),
        home.join(".bashrc"),
        home.join(".bash_profile"),
        home.join(".profile"),
    ];
    let existing: Vec<PathBuf> = candidates
        .into_iter()
        .filter(|p| std::fs::symlink_metadata(p).is_ok())
        .collect();
    if !existing.is_empty() {
        return Ok(existing);
    }
    let shell_env = std::env::var("SHELL").unwrap_or_default();
    let shell = Path::new(&shell_env)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if shell == "zsh" {
        return Ok(vec![zshrc]);
    }
    if shell == "bash" {
        #[cfg(target_os = "macos")]
        return Ok(vec![home.join(".bash_profile")]);
        #[cfg(not(target_os = "macos"))]
        return Ok(vec![home.join(".bashrc")]);
    }
    Ok(vec![home.join(".profile")])
}

#[cfg(not(target_os = "windows"))]
struct ManagedBlock {
    start: usize,
    end: usize,
    value: String,
}

/// 区块必须完整、独占行且只有一份。标记损坏或重复时拒绝猜测删除内容
#[cfg(not(target_os = "windows"))]
fn managed_block(content: &str) -> Result<Option<ManagedBlock>, String> {
    let start_opt = content.find(BEGIN);
    let stop_opt = content.find(END);
    if start_opt.is_none() && stop_opt.is_none() {
        return Ok(None);
    }
    let (Some(start), Some(stop)) = (start_opt, stop_opt) else {
        return Err("Incomplete or duplicate Kiro CLI configuration block".to_string());
    };
    if stop < start
        || start_opt != content.rfind(BEGIN)
        || stop_opt != content.rfind(END)
    {
        return Err("Incomplete or duplicate Kiro CLI configuration block".to_string());
    }
    let end = stop + END.len();
    let before_ok = start == 0 || content.as_bytes()[start - 1] == b'\n';
    let after_ok = end == content.len()
        || content.as_bytes()[end] == b'\n'
        || content[end..].starts_with("\r\n");
    if !before_ok || !after_ok {
        return Err("Incomplete or duplicate Kiro CLI configuration block".to_string());
    }

    let body = &content[start + BEGIN.len()..stop];
    static BODY_RE: OnceLock<Regex> = OnceLock::new();
    let re = BODY_RE.get_or_init(|| {
        Regex::new(r"^\r?\n(?:export KIRO_API_KEY=|set -gx KIRO_API_KEY )'([A-Za-z0-9_.-]{8,512})'\r?\n$")
            .unwrap()
    });
    let Some(caps) = re.captures(body) else {
        return Err("Incomplete or duplicate Kiro CLI configuration block".to_string());
    };
    Ok(Some(ManagedBlock {
        start,
        end,
        value: caps[1].to_string(),
    }))
}

#[cfg(not(target_os = "windows"))]
fn replace_block(content: &str, fish: bool, key: Option<&str>) -> Result<String, String> {
    let block = managed_block(content)?;
    match key {
        None => {
            let Some(b) = block else {
                return Ok(content.to_string());
            };
            let after = &content[b.end..];
            let trimmed_after = after
                .strip_prefix("\r\n")
                .or_else(|| after.strip_prefix('\n'))
                .unwrap_or(after);
            Ok(format!("{}{trimmed_after}", &content[..b.start]))
        }
        Some(k) => {
            let line = if fish {
                format!("set -gx {VAR} '{k}'")
            } else {
                format!("export {VAR}='{k}'")
            };
            let eol = if content.contains("\r\n") { "\r\n" } else { "\n" };
            let next = format!("{BEGIN}{eol}{line}{eol}{END}");
            if let Some(b) = block {
                Ok(format!("{}{next}{}", &content[..b.start], &content[b.end..]))
            } else {
                let sep = if !content.is_empty() && !content.ends_with('\n') {
                    eol
                } else {
                    ""
                };
                Ok(format!("{content}{sep}{next}{eol}"))
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn assert_regular_file(meta: &std::fs::Metadata) -> Result<(), String> {
    if !meta.is_file() || meta.len() > MAX_RC_BYTES {
        return Err("Invalid CLI configuration file or size".to_string());
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn read_contents_handle(file: &mut std::fs::File, meta: &std::fs::Metadata) -> Result<Vec<u8>, String> {
    assert_regular_file(meta)?;
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let expected = meta.len() as usize;
    let mut data = Vec::with_capacity(expected.min(MAX_RC_BYTES as usize));
    let mut limited = file.take(MAX_RC_BYTES + 1);
    limited.read_to_end(&mut data).map_err(|e| e.to_string())?;
    if data.len() != expected {
        return Err("CLI configuration changed while reading".to_string());
    }
    std::str::from_utf8(&data).map_err(|_| "Invalid UTF-8 in CLI configuration file".to_string())?;
    Ok(data)
}

#[cfg(not(target_os = "windows"))]
fn read_config_sync(actual: &Path) -> Result<(std::fs::Metadata, Vec<u8>), String> {
    let lmeta = std::fs::symlink_metadata(actual).map_err(|e| e.to_string())?;
    assert_regular_file(&lmeta)?;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_FLAGS)
        .open(actual)
        .map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    let data = read_contents_handle(&mut file, &meta)?;
    Ok((meta, data))
}

#[cfg(not(target_os = "windows"))]
struct PlannedUnixEdit {
    file: PathBuf,
    actual: PathBuf,
    entry_is_file: bool,
    original_meta: Option<std::fs::Metadata>,
    original_bytes: Vec<u8>,
    next: String,
    created: bool,
}

#[cfg(not(target_os = "windows"))]
fn edit_unix_sync(
    previous: &[KiroCliEnvFileRecord],
    key: Option<&str>,
) -> Result<Vec<KiroCliEnvFileRecord>, String> {
    let fish = fish_file();
    let mut targets = unix_rc_files()?;
    targets.push(fish.clone());

    let retained: Vec<KiroCliEnvFileRecord> = previous
        .iter()
        .filter(|item| !targets.iter().any(|t| t.to_string_lossy() == item.path))
        .cloned()
        .collect();

    let mut files = Vec::new();
    let mut edits = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let euid = unsafe { libc::geteuid() };

    for file in targets {
        let is_fish = file == fish;
        if is_fish {
            let fish_config_dir = file.parent().and_then(|p| p.parent());
            if !fish_config_dir.is_some_and(|d| d.exists()) {
                continue;
            }
        }
        let entry = match std::fs::symlink_metadata(&file) {
            Ok(m) => Some(m),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.to_string()),
        };
        if entry.is_none() && key.is_none() {
            continue;
        }
        let actual = if entry.is_some() {
            std::fs::canonicalize(&file).map_err(|e| e.to_string())?
        } else {
            file.clone()
        };
        if !seen.insert(actual.clone()) {
            return Err("Multiple CLI configurations resolve to one file".to_string());
        }

        let (original_meta, original_bytes) = if entry.is_some() {
            let (m, d) = read_config_sync(&actual)?;
            (Some(m), d)
        } else {
            (None, Vec::new())
        };
        let content = std::str::from_utf8(&original_bytes)
            .map_err(|_| "Invalid UTF-8 in CLI configuration file".to_string())?
            .to_string();
        let next = replace_block(&content, is_fish, key)?;
        let path_str = file.to_string_lossy().into_owned();
        let prior = previous.iter().find(|item| item.path == path_str);
        let created = prior.map(|p| p.created).unwrap_or(entry.is_none());

        if key.is_some() {
            files.push(KiroCliEnvFileRecord {
                path: path_str,
                created,
            });
        }
        if next == content {
            continue;
        }
        if next.len() as u64 > MAX_RC_BYTES {
            return Err("CLI configuration file too large".to_string());
        }
        if let Some(ref meta) = original_meta {
            let mode = meta.mode();
            if meta.nlink() != 1
                || (mode & 0o7000) != 0
                || (mode & 0o200) == 0
                || meta.uid() != euid
            {
                return Err("CLI configuration is not a writable regular file".to_string());
            }
        }
        edits.push(PlannedUnixEdit {
            file,
            actual,
            entry_is_file: entry.as_ref().is_some_and(|e| e.file_type().is_file()),
            original_meta,
            original_bytes,
            next,
            created,
        });
    }

    // 全部校验通过后再依次落盘，保留符号链接且绝不删除符号链接目标
    for edit in edits {
        let Some(orig_meta) = edit.original_meta else {
            if let Some(parent) = edit.file.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&edit.file)
                .map_err(|e| e.to_string())?;
            f.write_all(edit.next.as_bytes()).map_err(|e| e.to_string())?;
            continue;
        };

        let mut handle = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(OPEN_FLAGS)
            .open(&edit.actual)
            .map_err(|e| e.to_string())?;
        let current = handle.metadata().map_err(|e| e.to_string())?;
        if current.dev() != orig_meta.dev()
            || current.ino() != orig_meta.ino()
            || current.nlink() != 1
            || current.mode() != orig_meta.mode()
            || current.uid() != orig_meta.uid()
            || current.gid() != orig_meta.gid()
            || read_contents_handle(&mut handle, &current)? != edit.original_bytes
        {
            return Err("CLI configuration changed while saving".to_string());
        }
        if key.is_none() && edit.next.is_empty() && edit.created && edit.entry_is_file {
            drop(handle);
            let _ = std::fs::remove_file(&edit.file);
        } else {
            let bytes = edit.next.as_bytes();
            handle.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            handle.write_all(bytes).map_err(|e| e.to_string())?;
            handle
                .set_len(bytes.len() as u64)
                .map_err(|e| e.to_string())?;
        }
    }

    files.extend(retained);
    Ok(files)
}

#[cfg(not(target_os = "windows"))]
async fn edit_unix(
    previous: Vec<KiroCliEnvFileRecord>,
    key: Option<String>,
) -> Result<Vec<KiroCliEnvFileRecord>, String> {
    tokio::task::spawn_blocking(move || edit_unix_sync(&previous, key.as_deref()))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(not(target_os = "windows"))]
fn read_unix_sync() -> (Option<String>, Vec<String>) {
    let mut value: Option<String> = None;
    let mut locations = Vec::new();
    let Ok(mut targets) = unix_rc_files() else {
        return (None, locations);
    };
    targets.push(fish_file());

    for file in targets {
        let Ok(actual) = std::fs::canonicalize(&file) else {
            continue;
        };
        let Ok((_, data)) = read_config_sync(&actual) else {
            continue;
        };
        let Ok(content) = std::str::from_utf8(&data) else {
            continue;
        };
        if !content.contains(BEGIN) {
            continue;
        }
        locations.push(file.to_string_lossy().into_owned());
        if value.is_none() {
            if let Ok(Some(block)) = managed_block(content) {
                value = Some(block.value);
            }
        }
    }
    (value, locations)
}

#[cfg(not(target_os = "windows"))]
async fn read_unix() -> (Option<String>, Vec<String>) {
    tokio::task::spawn_blocking(read_unix_sync)
        .await
        .unwrap_or((None, Vec::new()))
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
        let prev = backup.map(|b| b.files).unwrap_or_default();
        let files = edit_unix(prev, Some(key)).await?;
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
        let prev = backup.as_ref().map(|b| b.files.clone()).unwrap_or_default();
        let retained = edit_unix(prev, None).await?;
        if let Some(mut b) = backup {
            if !retained.is_empty() {
                b.files = retained;
                set_kiro_cli_env_backup(Some(b));
                return Err("CLI 环境变量配置路径已变化，保留了旧路径记录，请手动核对".to_string());
            }
        }
    }
    set_kiro_cli_env_backup(None);
    log("info", &format!("[KiroCLI] 已移除 {VAR}"));
    Ok(kiro_cli_env_status().await)
}

pub fn kiro_cli_env_written() -> bool {
    get_kiro_cli_env_backup().is_some()
}

#[cfg(all(test, not(target_os = "windows")))]
mod tests {
    use super::*;

    #[test]
    fn managed_block_validates_and_preserves_unrelated_lines() {
        let base = "export FOO=bar\n# comment\n";
        let written = replace_block(base, false, Some("ksk_test_12345678")).unwrap();
        assert!(written.contains("export FOO=bar\n"));
        assert!(written.contains(BEGIN));
        assert!(written.contains("export KIRO_API_KEY='ksk_test_12345678'"));
        assert!(written.contains(END));

        let updated = replace_block(&written, false, Some("ksk_new_87654321")).unwrap();
        assert!(!updated.contains("ksk_test_12345678"));
        assert!(updated.contains("export KIRO_API_KEY='ksk_new_87654321'"));

        let removed = replace_block(&updated, false, None).unwrap();
        assert_eq!(removed, base);

        // Fish config preserves unrelated lines
        let fish_base = "set -gx OTHER 'val'\n";
        let fish_written = replace_block(fish_base, true, Some("ksk_fish_123456")).unwrap();
        assert!(fish_written.contains("set -gx OTHER 'val'\n"));
        assert!(fish_written.contains("set -gx KIRO_API_KEY 'ksk_fish_123456'"));
        assert_eq!(replace_block(&fish_written, true, None).unwrap(), fish_base);

        // Corrupt / incomplete / duplicate blocks abort
        assert!(replace_block(BEGIN, false, Some("ksk_test_12345678")).is_err());
        assert!(replace_block(END, false, None).is_err());
        let dup = format!("{written}\n{written}");
        assert!(replace_block(&dup, false, Some("ksk_test_12345678")).is_err());
        assert!(replace_block(&dup, false, None).is_err());
    }
}
