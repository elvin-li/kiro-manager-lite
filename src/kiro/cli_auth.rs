use crate::kiro::auth::KIRO_SOCIAL_PROFILE_ARN;
use crate::kiro::endpoints::{KIRO_OIDC_SCOPES, KIRO_START_URL};
use crate::logging::log;
use crate::proxy::clients::install::find_binary;
use crate::types::{KiroCliActive, DEFAULT_REGION};
use crate::util_child_env::apply_clean_env;
use crate::utils::{now_ms, truncate_chars, write_file_atomic};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const SOCIAL_TOKEN_KEY: &str = "kirocli:social:token";
const ODIC_TOKEN_KEY: &str = "kirocli:odic:token";
const ODIC_REG_KEY: &str = "kirocli:odic:device-registration";
const TOKEN_KEYS: &[&str] = &[SOCIAL_TOKEN_KEY, ODIC_TOKEN_KEY, ODIC_REG_KEY];

const STATE_IDC_START_URL: &str = "auth.idc.start-url";
const STATE_IDC_REGION: &str = "auth.idc.region";
const STATE_PROFILE: &str = "api.codewhisperer.profile";

const SOCIAL_PROFILE_NAME: &str = "Social_Default_Profile";
#[cfg(target_os = "macos")]
const SECURITY_BIN: &str = "/usr/bin/security";

pub fn kiro_cli_data_dir() -> PathBuf {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    #[cfg(target_os = "macos")]
    {
        home.join("Library")
            .join("Application Support")
            .join("kiro-cli")
    }
    #[cfg(target_os = "windows")]
    {
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"))
            .join("kiro-cli");
        let roaming = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("kiro-cli");
        if local.join("data.sqlite3").exists() || !roaming.exists() {
            local
        } else {
            roaming
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"))
            .join("kiro-cli")
    }
}

fn kiro_cli_db_path() -> PathBuf {
    kiro_cli_data_dir().join("data.sqlite3")
}

fn kiro_cli_fixed_paths() -> Vec<PathBuf> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    #[cfg(target_os = "windows")]
    {
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        let program_files = std::env::var_os("ProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("C:\\Program Files"))
            .join("Kiro-Cli");
        vec![
            local.join("kiro-cli").join("kiro-cli.exe"),
            program_files.join("kiro-cli.exe"),
            program_files.join("bin").join("kiro-cli.exe"),
        ]
    }
    #[cfg(not(target_os = "windows"))]
    {
        vec![
            home.join(".local").join("bin").join("kiro-cli"),
            PathBuf::from("/usr/local/bin/kiro-cli"),
            PathBuf::from("/opt/homebrew/bin/kiro-cli"),
            PathBuf::from("/Applications/Kiro CLI.app/Contents/MacOS/kiro-cli"),
        ]
    }
}

pub fn find_kiro_cli_binary(extra_dirs: &[String]) -> Option<String> {
    if let Some(fixed) = kiro_cli_fixed_paths().into_iter().find(|p| p.exists()) {
        return Some(fixed.to_string_lossy().into_owned());
    }
    find_binary("kiro-cli", extra_dirs)
}

#[derive(Debug, Clone)]
pub struct KiroCliDbInfo {
    pub db_path: String,
    pub db_exists: bool,
}

pub fn kiro_cli_db() -> KiroCliDbInfo {
    let db = kiro_cli_db_path();
    let db_exists = db.exists();
    KiroCliDbInfo {
        db_path: db.to_string_lossy().into_owned(),
        db_exists,
    }
}

pub fn assert_kiro_cli_db() -> Result<String, String> {
    let info = kiro_cli_db();
    if !info.db_exists {
        return Err("未找到 kiro-cli 数据库，请先安装并至少运行 / 登录过一次 kiro-cli".to_string());
    }
    Ok(info.db_path)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

pub fn kiro_cli_revealable_path(target: &str) -> Option<String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return None;
    }
    let resolved = normalize_lexical(Path::new(trimmed));
    let data_dir = normalize_lexical(&kiro_cli_data_dir());

    if let Ok(rel) = resolved.strip_prefix(&data_dir) {
        if !rel.as_os_str().is_empty() {
            return Some(resolved.to_string_lossy().into_owned());
        }
    }

    let bin = find_kiro_cli_binary(&[])?;
    let bin_resolved = normalize_lexical(Path::new(&bin));
    #[cfg(target_os = "windows")]
    let same = bin_resolved.to_string_lossy().to_lowercase()
        == resolved.to_string_lossy().to_lowercase();
    #[cfg(not(target_os = "windows"))]
    let same = bin_resolved == resolved;

    if same {
        Some(resolved.to_string_lossy().into_owned())
    } else {
        None
    }
}

async fn exec_cli(cmd: &str, args: &[String], timeout_ms: u64) -> (i32, String, String) {
    let cmd_owned = cmd.to_string();
    let args_owned = args.to_vec();
    let fut = tokio::task::spawn_blocking(move || {
        let mut command = Command::new(&cmd_owned);
        command.args(&args_owned);
        apply_clean_env(&mut command);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        match command.output() {
            Ok(out) => (
                out.status.code().unwrap_or(if out.status.success() { 0 } else { 1 }),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ),
            Err(e) => (1, String::new(), e.to_string()),
        }
    });

    match tokio::time::timeout(Duration::from_millis(timeout_ms), fut).await {
        Ok(Ok(res)) => res,
        _ => (1, String::new(), "command timed out".to_string()),
    }
}

#[cfg(target_os = "macos")]
async fn keychain_read(service: &str) -> Option<String> {
    let args = vec![
        "find-generic-password".to_string(),
        "-a".to_string(),
        "".to_string(),
        "-s".to_string(),
        service.to_string(),
        "-w".to_string(),
    ];
    let (code, stdout, _) = exec_cli(SECURITY_BIN, &args, 15_000).await;
    if code == 0 {
        Some(stdout.trim_end_matches('\n').to_string())
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
async fn keychain_write(service: &str, value: &str) -> Result<(), String> {
    let args = vec![
        "add-generic-password".to_string(),
        "-U".to_string(),
        "-a".to_string(),
        "".to_string(),
        "-s".to_string(),
        service.to_string(),
        "-w".to_string(),
        value.to_string(),
    ];
    let (code, _, stderr) = exec_cli(SECURITY_BIN, &args, 15_000).await;
    if code != 0 {
        return Err(format!(
            "写入钥匙串 {service} 失败：{}",
            truncate_chars(stderr.trim(), 200)
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
async fn keychain_delete(service: &str) {
    let args = vec![
        "delete-generic-password".to_string(),
        "-a".to_string(),
        "".to_string(),
        "-s".to_string(),
        service.to_string(),
    ];
    let _ = exec_cli(SECURITY_BIN, &args, 15_000).await;
}

struct DbSnapshot {
    auth_kv: HashMap<String, String>,
    state: HashMap<String, String>,
}

fn with_db<T, F>(db_path: &str, f: F) -> Result<T, String>
where
    F: FnOnce(&Connection) -> Result<T, String>,
{
    let conn = Connection::open(db_path).map_err(|e| e.to_string())?;
    conn.busy_timeout(Duration::from_millis(5000))
        .map_err(|e| e.to_string())?;
    f(&conn)
}

fn read_db_snapshot(conn: &Connection) -> Result<DbSnapshot, String> {
    let mut auth_kv = HashMap::new();
    for key in TOKEN_KEYS {
        let val: Option<String> = conn
            .query_row("SELECT value FROM auth_kv WHERE key = ?1", [key], |r| r.get(0))
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some(v) = val {
            auth_kv.insert((*key).to_string(), v);
        }
    }
    let mut state = HashMap::new();
    for key in [STATE_IDC_START_URL, STATE_IDC_REGION, STATE_PROFILE] {
        let val: Option<String> = conn
            .query_row("SELECT value FROM state WHERE key = ?1", [key], |r| r.get(0))
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some(v) = val {
            state.insert(key.to_string(), v);
        }
    }
    Ok(DbSnapshot { auth_kv, state })
}

fn upsert_auth_kv(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO auth_kv(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn delete_auth_kv(conn: &Connection, key: &str) -> Result<(), String> {
    conn.execute("DELETE FROM auth_kv WHERE key = ?1", [key])
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn upsert_state(conn: &Connection, key: &str, json_value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO state(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, json_value],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn delete_state(conn: &Connection, key: &str) -> Result<(), String> {
    conn.execute("DELETE FROM state WHERE key = ?1", [key])
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CliAuthBackup {
    written_at: i64,
    account: String,
    auth_kv: HashMap<String, String>,
    state: HashMap<String, String>,
    keychain: HashMap<String, Option<String>>,
}

async fn backup_before(
    data_dir: &Path,
    snapshot: DbSnapshot,
    account_label: &str,
) -> Result<String, String> {
    #[allow(unused_mut)]
    let mut keychain: HashMap<String, Option<String>> = HashMap::new();
    #[cfg(target_os = "macos")]
    {
        for key in TOKEN_KEYS {
            keychain.insert((*key).to_string(), keychain_read(key).await);
        }
    }
    let backup = CliAuthBackup {
        written_at: now_ms(),
        account: account_label.to_string(),
        auth_kv: snapshot.auth_kv,
        state: snapshot.state,
        keychain,
    };
    let stamp = chrono::Utc::now().format("%Y%m%d%H%M%S").to_string();
    let file = data_dir.join(format!("kml-cli-backup-{stamp}.json"));
    let json = serde_json::to_string_pretty(&backup).map_err(|e| e.to_string())?;
    write_file_atomic(&file, json.as_bytes(), Some(0o600))
        .await
        .map_err(|e| e.to_string())?;
    Ok(file.to_string_lossy().into_owned())
}

async fn run_kiro_cli(args: &[&str], timeout_ms: u64) -> Option<(i32, String, String)> {
    let bin = find_kiro_cli_binary(&[])?;
    let args_vec: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    Some(exec_cli(&bin, &args_vec, timeout_ms).await)
}

struct VerifyOutcome {
    verified: bool,
    account_type: Option<String>,
    verify_error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WhoamiJson {
    account_type: Option<String>,
    email: Option<String>,
}

async fn verify_with_cli() -> VerifyOutcome {
    let Some((code, stdout, stderr)) = run_kiro_cli(&["whoami", "-f", "json"], 15_000).await else {
        return VerifyOutcome {
            verified: false,
            account_type: None,
            verify_error: Some("未找到 kiro-cli 可执行文件，跳过校验".to_string()),
        };
    };
    if code != 0 {
        let combined = format!("{stdout}\n{stderr}");
        let first_line = combined
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("whoami 执行失败");
        return VerifyOutcome {
            verified: false,
            account_type: None,
            verify_error: Some(truncate_chars(first_line, 200)),
        };
    }
    if let Ok(data) = serde_json::from_str::<WhoamiJson>(stdout.trim()) {
        VerifyOutcome {
            verified: true,
            account_type: data.account_type,
            verify_error: None,
        }
    } else {
        VerifyOutcome {
            verified: true,
            account_type: None,
            verify_error: None,
        }
    }
}

pub struct WriteKiroCliInput {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_iso: String,
    pub auth_method: String,
    pub provider: String,
    pub region: Option<String>,
    pub start_url: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub profile_arn: Option<String>,
}

#[derive(Debug, Clone)]
pub struct KiroCliWriteResult {
    pub db_path: String,
    pub backup_path: Option<String>,
    pub keychain_written: bool,
    pub verified: bool,
    pub account_type: Option<String>,
    pub verify_error: Option<String>,
    pub notes: Vec<String>,
}

fn client_secret_expiry() -> String {
    (chrono::Utc::now() + chrono::Duration::days(90))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn social_provider(provider: &str) -> Result<&'static str, String> {
    match provider {
        "Github" => Ok("github"),
        "Google" => Ok("google"),
        _ => Err(format!("社交登录只支持 Github / Google，收到：{provider}")),
    }
}

pub async fn write_kiro_cli_auth(input: WriteKiroCliInput) -> Result<KiroCliWriteResult, String> {
    let db_path = assert_kiro_cli_db()?;
    let data_dir = PathBuf::from(&db_path)
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(kiro_cli_data_dir);
    let region = input
        .region
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_REGION)
        .to_string();
    let mut notes: Vec<String> = Vec::new();
    let is_social = input.auth_method == "social";

    if !is_social
        && (input.client_id.as_deref().unwrap_or("").is_empty()
            || input.client_secret.as_deref().unwrap_or("").is_empty())
    {
        return Err("IdC / BuilderId 账号需要 clientId 与 clientSecret 才能写入 kiro-cli".to_string());
    }

    let db_path_clone = db_path.clone();
    let snapshot = tokio::task::spawn_blocking(move || with_db(&db_path_clone, read_db_snapshot))
        .await
        .map_err(|e| e.to_string())??;

    let backup_path = backup_before(
        &data_dir,
        snapshot,
        &format!("{}/{}", input.provider, input.auth_method),
    )
    .await?;

    let social_arn = input
        .profile_arn
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(KIRO_SOCIAL_PROFILE_ARN)
        .to_string();

    let social_token_json = if is_social {
        Some(
            serde_json::json!({
                "access_token": input.access_token,
                "refresh_token": input.refresh_token,
                "expires_at": input.expires_at_iso,
                "profile_arn": social_arn,
                "provider": social_provider(&input.provider)?,
                "auth_method": "social",
            })
            .to_string(),
        )
    } else {
        None
    };

    let odic_token_json = if !is_social {
        Some(
            serde_json::json!({
                "access_token": input.access_token,
                "expires_at": input.expires_at_iso,
                "refresh_token": input.refresh_token,
                "region": region,
                "start_url": serde_json::Value::Null,
                "oauth_flow": "DeviceCode",
                "scopes": KIRO_OIDC_SCOPES,
            })
            .to_string(),
        )
    } else {
        None
    };

    let odic_reg_json = if !is_social {
        Some(
            serde_json::json!({
                "client_id": input.client_id,
                "client_secret": input.client_secret,
                "client_secret_expires_at": client_secret_expiry(),
                "region": region,
                "oauth_flow": "DeviceCode",
                "scopes": KIRO_OIDC_SCOPES,
            })
            .to_string(),
        )
    } else {
        None
    };

    let keychain_written = {
        #[cfg(target_os = "macos")]
        {
            if is_social {
                keychain_write(SOCIAL_TOKEN_KEY, social_token_json.as_deref().unwrap()).await?;
                keychain_delete(ODIC_TOKEN_KEY).await;
                keychain_delete(ODIC_REG_KEY).await;
            } else {
                keychain_write(ODIC_TOKEN_KEY, odic_token_json.as_deref().unwrap()).await?;
                keychain_write(ODIC_REG_KEY, odic_reg_json.as_deref().unwrap()).await?;
                keychain_delete(SOCIAL_TOKEN_KEY).await;
            }
            true
        }
        #[cfg(not(target_os = "macos"))]
        {
            notes.push("当前平台不写钥匙串，仅写入 data.sqlite3（kiro-cli 会从中读取）".to_string());
            false
        }
    };

    let db_path_write = db_path.clone();
    let start_url = input
        .start_url
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(KIRO_START_URL)
        .to_string();
    let region_write = region.clone();
    tokio::task::spawn_blocking(move || {
        with_db(&db_path_write, |conn| {
            if is_social {
                upsert_auth_kv(conn, SOCIAL_TOKEN_KEY, social_token_json.as_deref().unwrap())?;
                delete_auth_kv(conn, ODIC_TOKEN_KEY)?;
                delete_auth_kv(conn, ODIC_REG_KEY)?;
                let profile_val = serde_json::json!({
                    "arn": social_arn,
                    "profile_name": SOCIAL_PROFILE_NAME,
                })
                .to_string();
                upsert_state(conn, STATE_PROFILE, &profile_val)?;
                delete_state(conn, STATE_IDC_START_URL)?;
                delete_state(conn, STATE_IDC_REGION)?;
            } else {
                upsert_auth_kv(conn, ODIC_TOKEN_KEY, odic_token_json.as_deref().unwrap())?;
                upsert_auth_kv(conn, ODIC_REG_KEY, odic_reg_json.as_deref().unwrap())?;
                delete_auth_kv(conn, SOCIAL_TOKEN_KEY)?;
                let start_json = serde_json::to_string(&start_url).map_err(|e| e.to_string())?;
                let region_json =
                    serde_json::to_string(&region_write).map_err(|e| e.to_string())?;
                upsert_state(conn, STATE_IDC_START_URL, &start_json)?;
                upsert_state(conn, STATE_IDC_REGION, &region_json)?;
                delete_state(conn, STATE_PROFILE)?;
            }
            Ok(())
        })
    })
    .await
    .map_err(|e| e.to_string())??;

    log(
        "info",
        &format!(
            "[KiroCLI] 已写入账号凭证（{} / {}）",
            input.provider, input.auth_method
        ),
    );

    let verify = verify_with_cli().await;
    if let Some(ref at) = verify.account_type {
        notes.push(format!("kiro-cli 识别为：{at}"));
    }
    if !verify.verified {
        if let Some(ref ve) = verify.verify_error {
            notes.push(format!("校验未通过：{ve}"));
        }
    }

    Ok(KiroCliWriteResult {
        db_path,
        backup_path: Some(backup_path),
        keychain_written,
        verified: verify.verified,
        account_type: verify.account_type,
        verify_error: if verify.verified {
            None
        } else {
            verify.verify_error
        },
        notes,
    })
}

async fn read_kiro_cli_whoami() -> Option<(Option<String>, Option<String>)> {
    let (code, stdout, _) = run_kiro_cli(&["whoami", "-f", "json"], 15_000).await?;
    if code != 0 {
        return None;
    }
    let data: WhoamiJson = serde_json::from_str(stdout.trim()).ok()?;
    Some((data.account_type, data.email))
}

fn refresh_token_of(raw: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Tok {
        refresh_token: Option<String>,
    }
    serde_json::from_str::<Tok>(raw)
        .ok()
        .and_then(|t| t.refresh_token)
        .filter(|s| !s.is_empty())
}

async fn read_kiro_cli_refresh_token() -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();
    #[cfg(target_os = "macos")]
    {
        if let Some(v) = keychain_read(SOCIAL_TOKEN_KEY).await {
            candidates.push(v);
        }
        if let Some(v) = keychain_read(ODIC_TOKEN_KEY).await {
            candidates.push(v);
        }
    }
    let info = kiro_cli_db();
    if info.db_exists {
        let db_path = info.db_path;
        if let Ok(Ok(from_db)) = tokio::task::spawn_blocking(move || {
            with_db(&db_path, |conn| {
                let mut out = Vec::new();
                for key in [SOCIAL_TOKEN_KEY, ODIC_TOKEN_KEY] {
                    if let Ok(Some(v)) = conn
                        .query_row("SELECT value FROM auth_kv WHERE key = ?1", [key], |r| {
                            r.get::<_, String>(0)
                        })
                        .optional()
                    {
                        out.push(v);
                    }
                }
                Ok(out)
            })
        })
        .await
        {
            candidates.extend(from_db);
        }
    }

    for raw in candidates {
        if let Some(tok) = refresh_token_of(&raw) {
            return Some(tok);
        }
    }
    None
}

pub async fn read_kiro_cli_active() -> Option<KiroCliActive> {
    let (who, refresh_token) = tokio::join!(read_kiro_cli_whoami(), read_kiro_cli_refresh_token());
    if who.is_none() && refresh_token.is_none() {
        return None;
    }
    let (account_type, email) = who.unwrap_or((None, None));
    Some(KiroCliActive {
        account_type,
        email,
        refresh_token,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogoutKiroCliResult {
    pub cleared: bool,
    pub keychain_cleared: bool,
}

pub async fn logout_kiro_cli() -> Result<LogoutKiroCliResult, String> {
    let info = kiro_cli_db();
    let keychain_cleared = {
        #[cfg(target_os = "macos")]
        {
            for key in TOKEN_KEYS {
                keychain_delete(key).await;
            }
            true
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    };
    if info.db_exists {
        let db_path = info.db_path;
        tokio::task::spawn_blocking(move || {
            with_db(&db_path, |conn| {
                for key in TOKEN_KEYS {
                    delete_auth_kv(conn, key)?;
                }
                for key in [STATE_IDC_START_URL, STATE_IDC_REGION, STATE_PROFILE] {
                    delete_state(conn, key)?;
                }
                Ok(())
            })
        })
        .await
        .map_err(|e| e.to_string())??;
    }
    log(
        "info",
        "[KiroCLI] 已退出 kiro-cli 登录（清理钥匙串与 data.sqlite3 凭证）",
    );
    Ok(LogoutKiroCliResult {
        cleared: true,
        keychain_cleared,
    })
}
