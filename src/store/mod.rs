pub mod aux;

use crate::events::{emit, AppEvent};
use crate::logging::log;
use crate::runtime::spawn;
use crate::types::{
    normalize_subscription_type, AccountStoreData, AppSettings, CloudConfirmation, CloudConsent,
    KeyGatewayData, MachineIdBackup, ProxyAccountUsage, ProxyApiKey, ProxyClientConnection,
    ProxyConfig, ProxyKeyUsage, ProxyModelCache, RelayProvider, RelayServerConfig, RelayState,
    CLOUD_PRESETS, DEFAULT_AWS_SDK_VERSION, DEFAULT_CLOUD_URL, DEFAULT_KIRO_IDE_VERSION,
    DEFAULT_PRIMARY_COLOR, DEFAULT_REGION, LEGACY_DEFAULT_AWS_SDK_VERSION,
    LEGACY_DEFAULT_KIRO_IDE_VERSION,
};
use crate::utils::write_file_atomic_sync;
use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use pbkdf2::pbkdf2_hmac;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Sha256, Sha512};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};

const STORE_NAME: &str = "kiro-account-lite";
pub const PRE_UPGRADE_STORE_COPY: &str = "kiro-account-lite.pre-v1038";
pub const PRE_RUST_STORE_COPY: &str = "kiro-account-lite.pre-rust";
const ENCRYPTION_KEY: &[u8] = b"kiro-account-lite-local-key";
const MAGIC_GCM: &[u8; 5] = b"KMLR1";
const STORE_FLUSH_MS: u64 = 300;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ShellApproveYamlBackup {
    #[serde(default)]
    pub existed: bool,
    #[serde(default)]
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ShellApproveSettingsBackup {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub had_trusted_commands: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trusted_commands: Option<Value>,
    #[serde(default)]
    pub had_command_denylist: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_denylist: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ShellApproveBackup {
    #[serde(default)]
    pub saved_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yaml: Option<ShellApproveYamlBackup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<ShellApproveSettingsBackup>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProxyClientBackupFile {
    pub path: String,
    pub existed: bool,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProxyClientBackup {
    pub saved_at: i64,
    #[serde(default)]
    pub files: Vec<ProxyClientBackupFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct KiroCliEnvBackup {
    #[serde(default)]
    pub written_at: i64,
    #[serde(default)]
    pub files: Vec<KiroCliEnvFileRecord>,
    #[serde(default)]
    pub previous_windows_value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct KiroCliEnvFileRecord {
    pub path: String,
    pub created: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreSchema {
    #[serde(default)]
    pub account_data: AccountStoreData,
    #[serde(default)]
    pub settings: Value,
    #[serde(default)]
    pub key_data: KeyGatewayData,
    #[serde(default)]
    pub shell_approve_backup: Option<Value>,
    #[serde(default)]
    pub machine_id_backup: Option<MachineIdBackup>,
    #[serde(default)]
    pub proxy_config: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_usage: Option<Vec<ProxyAccountUsage>>,
    #[serde(default)]
    pub proxy_models: Option<ProxyModelCache>,
    #[serde(default)]
    pub proxy_codex_template: Option<Map<String, Value>>,
    #[serde(default)]
    pub proxy_client_backups: HashMap<String, ProxyClientBackup>,
    #[serde(default)]
    pub proxy_client_paths: HashMap<String, String>,
    #[serde(default)]
    pub proxy_client_connections: HashMap<String, ProxyClientConnection>,
    #[serde(default)]
    pub proxy_api_keys: Vec<ProxyApiKey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_key_usage: Option<HashMap<String, ProxyKeyUsage>>,
    #[serde(default)]
    pub proxy_payload_default153600: bool,
    #[serde(default)]
    pub proxy_require_key_default: bool,
    #[serde(default)]
    pub relay_providers: Vec<RelayProvider>,
    #[serde(default)]
    pub relay_current_id: Option<String>,
    #[serde(default)]
    pub relay_server_config: RelayServerConfig,
    #[serde(default)]
    pub relay_client_keys: HashMap<String, String>,
    #[serde(default)]
    pub kiro_cli_env_backup: Option<KiroCliEnvBackup>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for StoreSchema {
    fn default() -> Self {
        Self {
            account_data: AccountStoreData::default(),
            settings: serde_json::to_value(AppSettings::default())
                .unwrap_or(Value::Object(Map::new())),
            key_data: KeyGatewayData::default(),
            shell_approve_backup: None,
            machine_id_backup: None,
            proxy_config: serde_json::to_value(ProxyConfig::default())
                .unwrap_or(Value::Object(Map::new())),
            proxy_usage: None,
            proxy_models: None,
            proxy_codex_template: None,
            proxy_client_backups: HashMap::new(),
            proxy_client_paths: HashMap::new(),
            proxy_client_connections: HashMap::new(),
            proxy_api_keys: Vec::new(),
            proxy_key_usage: None,
            proxy_payload_default153600: false,
            proxy_require_key_default: false,
            relay_providers: Vec::new(),
            relay_current_id: None,
            relay_server_config: RelayServerConfig::default(),
            relay_client_keys: HashMap::new(),
            kiro_cli_env_backup: None,
            extra: Map::new(),
        }
    }
}

struct StoreRuntime {
    data_dir: PathBuf,
    snapshot: Option<StoreSchema>,
    account_arc: Option<Arc<AccountStoreData>>,
    key_arc: Option<Arc<KeyGatewayData>>,
    dirty: bool,
    flush_scheduled: bool,
    /// Fail-safe lock: if an existing non-empty store file failed decryption or JSON parsing,
    /// NEVER overwrite it on disk with empty defaults.
    load_failed_lock: bool,
}

static STORE: OnceLock<Arc<RwLock<StoreRuntime>>> = OnceLock::new();

pub fn default_electron_user_data_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("KIRO_LITE_DATA_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(target_os = "macos")]
    {
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(STORE_NAME)
    }
    #[cfg(target_os = "windows")]
    {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(STORE_NAME)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(STORE_NAME)
    }
}

fn runtime() -> &'static Arc<RwLock<StoreRuntime>> {
    STORE.get_or_init(|| {
        Arc::new(RwLock::new(StoreRuntime {
            data_dir: default_electron_user_data_dir(),
            snapshot: None,
            account_arc: None,
            key_arc: None,
            dirty: false,
            flush_scheduled: false,
            load_failed_lock: false,
        }))
    })
}

/// Initialize store with the upstream Electron userData path (`kiro-account-lite`),
/// ignoring framework identifiers unless `KIRO_LITE_DATA_DIR` is explicitly passed.
pub fn init_store() {
    let dir = default_electron_user_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    {
        let mut g = runtime().write().unwrap();
        g.data_dir = dir;
        g.snapshot = None;
        g.account_arc = None;
        g.key_arc = None;
        g.dirty = false;
        g.flush_scheduled = false;
        g.load_failed_lock = false;
    }
    ensure_backup_dir();
}

/// Test/explicit override helper.
pub fn init_store_at(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    {
        let mut g = runtime().write().unwrap();
        g.data_dir = dir;
        g.snapshot = None;
        g.account_arc = None;
        g.key_arc = None;
        g.dirty = false;
        g.flush_scheduled = false;
        g.load_failed_lock = false;
    }
    ensure_backup_dir();
}

pub fn get_data_dir() -> PathBuf {
    runtime().read().unwrap().data_dir.clone()
}

pub fn get_store_path() -> PathBuf {
    get_data_dir().join(format!("{STORE_NAME}.json"))
}

pub fn get_backup_dir() -> PathBuf {
    get_data_dir().join("backups")
}

pub fn ensure_backup_dir() -> PathBuf {
    let dir = get_backup_dir();
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn is_load_failed_locked() -> bool {
    runtime().read().unwrap().load_failed_lock
}

/// Encrypt using Electron `conf` v16 compatible format:
/// `[16-byte random IV][b':'][AES-256-CBC PKCS7(PBKDF2-HMAC-SHA512("kiro-account-lite-local-key", iv, 10000, 32))]`
pub fn encrypt_store_bytes(plain: &[u8]) -> Result<Vec<u8>, String> {
    let mut iv = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut iv);

    let mut key = [0u8; 32];
    pbkdf2_hmac::<Sha512>(ENCRYPTION_KEY, &iv, 10_000, &mut key);

    type Aes256CbcEnc = cbc::Encryptor<aes::Aes256>;
    let enc = Aes256CbcEnc::new_from_slices(&key, &iv).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; plain.len() + 16];
    buf[..plain.len()].copy_from_slice(plain);
    let ct = enc
        .encrypt_padded_mut::<Pkcs7>(&mut buf, plain.len())
        .map_err(|e| e.to_string())?;

    let mut out = Vec::with_capacity(16 + 1 + ct.len());
    out.extend_from_slice(&iv);
    out.push(b':');
    out.extend_from_slice(ct);
    Ok(out)
}

pub fn decrypt_store_bytes(raw: &[u8]) -> Result<String, String> {
    if raw.starts_with(MAGIC_GCM) && raw.len() > MAGIC_GCM.len() + 16 + 12 {
        let rest = &raw[MAGIC_GCM.len()..];
        let salt = &rest[..16];
        let nonce = &rest[16..28];
        let ct = &rest[28..];
        let mut key = [0u8; 32];
        pbkdf2_hmac::<Sha256>(ENCRYPTION_KEY, salt, 10_000, &mut key);
        let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| e.to_string())?;
        let plain = cipher
            .decrypt(Nonce::from_slice(nonce), ct)
            .map_err(|e| e.to_string())?;
        return String::from_utf8(plain).map_err(|e| e.to_string());
    }

    // Electron conf (v16 & v10): [16-byte IV][b':'][AES-256-CBC ciphertext]
    if raw.len() > 17 && raw[16] == b':' {
        let iv = &raw[..16];
        let ct = &raw[17..];
        let legacy_str_salt = String::from_utf8_lossy(iv).into_owned();
        let salts: [&[u8]; 2] = [iv, legacy_str_salt.as_bytes()];

        for salt in salts {
            let mut key = [0u8; 32];
            pbkdf2_hmac::<Sha512>(ENCRYPTION_KEY, salt, 10_000, &mut key);
            type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;
            if let Ok(dec) = Aes256CbcDec::new_from_slices(&key, iv) {
                let mut buf = ct.to_vec();
                if let Ok(plain) = dec.decrypt_padded_mut::<Pkcs7>(&mut buf) {
                    if let Ok(text) = String::from_utf8(plain.to_vec()) {
                        let clean = text.strip_prefix('\u{feff}').unwrap_or(&text);
                        if clean.trim_start().starts_with('{') {
                            return Ok(text);
                        }
                    }
                }
            }
        }
        return Err("conf AES-256-CBC decryption failed".to_string());
    }

    // Fallback plaintext UTF-8 JSON
    let text = String::from_utf8(raw.to_vec()).map_err(|e| e.to_string())?;
    let clean = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if !clean.trim_start().starts_with('{') {
        return Err("store payload is not valid JSON object".to_string());
    }
    Ok(text)
}

fn parse_section<T: serde::de::DeserializeOwned + Default>(
    obj: &mut Map<String, Value>,
    key: &str,
) -> T {
    let Some(val) = obj.remove(key) else {
        return T::default();
    };
    match serde_json::from_value::<T>(val) {
        Ok(parsed) => parsed,
        Err(e) => {
            log(
                "error",
                &format!("[Store] 解析分区 {key} 失败，已回退默认以避免阻断其它数据: {e}"),
            );
            T::default()
        }
    }
}

fn parse_opt_section<T: serde::de::DeserializeOwned>(
    obj: &mut Map<String, Value>,
    key: &str,
) -> Option<T> {
    let val = obj.remove(key)?;
    if val.is_null() {
        return None;
    }
    match serde_json::from_value::<T>(val) {
        Ok(parsed) => Some(parsed),
        Err(e) => {
            log("warn", &format!("[Store] 解析可选分区 {key} 失败: {e}"));
            None
        }
    }
}

/// Section-by-section parsing so a malformed secondary section can NEVER discard `accountData` or `keyData`,
/// and any unknown top-level keys are preserved in `extra`.
pub fn parse_schema_resilient(text: &str) -> Result<StoreSchema, String> {
    let clean = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut root = serde_json::from_str::<Map<String, Value>>(clean).map_err(|e| e.to_string())?;

    let mut schema = StoreSchema::default();
    schema.account_data = parse_section(&mut root, "accountData");
    if let Some(v) = root.remove("settings") {
        schema.settings = v;
    }
    schema.key_data = parse_section(&mut root, "keyData");
    schema.shell_approve_backup = root.remove("shellApproveBackup").filter(|v| !v.is_null());
    schema.machine_id_backup = parse_opt_section(&mut root, "machineIdBackup");
    if let Some(v) = root.remove("proxyConfig") {
        schema.proxy_config = v;
    }
    schema.proxy_usage = parse_opt_section(&mut root, "proxyUsage");
    schema.proxy_models = parse_opt_section(&mut root, "proxyModels");
    schema.proxy_codex_template = parse_opt_section(&mut root, "proxyCodexTemplate");
    schema.proxy_client_backups = parse_section(&mut root, "proxyClientBackups");
    schema.proxy_client_paths = parse_section(&mut root, "proxyClientPaths");
    schema.proxy_client_connections = parse_section(&mut root, "proxyClientConnections");
    schema.proxy_api_keys = parse_section(&mut root, "proxyApiKeys");
    schema.proxy_key_usage = parse_opt_section(&mut root, "proxyKeyUsage");
    schema.proxy_payload_default153600 = root
        .remove("proxyPayloadDefault153600")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    schema.proxy_require_key_default = root
        .remove("proxyRequireKeyDefault")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    schema.relay_providers = parse_section(&mut root, "relayProviders");
    schema.relay_current_id = parse_opt_section(&mut root, "relayCurrentId");
    schema.relay_server_config = parse_section(&mut root, "relayServerConfig");
    schema.relay_client_keys = parse_section(&mut root, "relayClientKeys");
    schema.kiro_cli_env_backup = parse_opt_section(&mut root, "kiroCliEnvBackup");
    schema.extra = root;
    Ok(schema)
}

fn load_schema_from_disk(data_dir: &PathBuf) -> (StoreSchema, bool) {
    let file = data_dir.join(format!("{STORE_NAME}.json"));
    let Ok(bytes) = std::fs::read(&file) else {
        return (StoreSchema::default(), false);
    };
    if bytes.is_empty() {
        return (StoreSchema::default(), false);
    }
    let text = match decrypt_store_bytes(&bytes) {
        Ok(t) => t,
        Err(e) => {
            log(
                "error",
                &format!(
                    "[Store] 解密现有主库失败，已锁定写入以防丢失账号 ({}): {e}",
                    file.display()
                ),
            );
            return (StoreSchema::default(), true);
        }
    };
    match parse_schema_resilient(&text) {
        Ok(schema) => (schema, false),
        Err(e) => {
            log(
                "error",
                &format!(
                    "[Store] 解析现有主库 JSON 失败，已锁定写入以防丢失账号 ({}): {e}",
                    file.display()
                ),
            );
            (StoreSchema::default(), true)
        }
    }
}

fn ensure_loaded_locked(g: &mut StoreRuntime) {
    if g.snapshot.is_none() {
        let (schema, failed_lock) = load_schema_from_disk(&g.data_dir);
        g.snapshot = Some(schema);
        g.load_failed_lock = failed_lock;
    }
}

fn backup_before_first_rust_write(data_dir: &PathBuf) {
    let source = data_dir.join(format!("{STORE_NAME}.json"));
    let backup = data_dir.join(format!("{PRE_RUST_STORE_COPY}.json"));
    if source.exists() && !backup.exists() {
        let _ = std::fs::copy(&source, &backup);
    }
}

fn write_snapshot_to_disk(data_dir: &PathBuf, schema: &StoreSchema) {
    backup_before_first_rust_write(data_dir);
    let file = data_dir.join(format!("{STORE_NAME}.json"));
    let Ok(json) = serde_json::to_vec_pretty(schema) else {
        return;
    };
    if let Ok(enc) = encrypt_store_bytes(&json) {
        let _ = write_file_atomic_sync(&file, &enc);
    }
}

pub fn flush_store() {
    let (data_dir, to_write) = {
        let mut g = runtime().write().unwrap();
        g.flush_scheduled = false;
        if g.load_failed_lock {
            g.dirty = false;
            return;
        }
        if !g.dirty {
            return;
        }
        g.dirty = false;
        (g.data_dir.clone(), g.snapshot.clone())
    };
    if let Some(schema) = to_write {
        write_snapshot_to_disk(&data_dir, &schema);
    }
}

fn mark_dirty_and_schedule() {
    let should_spawn = {
        let mut g = runtime().write().unwrap();
        if g.load_failed_lock {
            return;
        }
        g.dirty = true;
        if g.flush_scheduled {
            false
        } else {
            g.flush_scheduled = true;
            true
        }
    };
    if should_spawn {
        spawn(async {
            tokio::time::sleep(std::time::Duration::from_millis(STORE_FLUSH_MS)).await;
            flush_store();
        });
    }
}

pub fn reset_store_data() {
    let file = get_store_path();
    {
        let mut g = runtime().write().unwrap();
        g.dirty = false;
        g.flush_scheduled = false;
        g.load_failed_lock = false;
        g.snapshot = Some(StoreSchema::default());
        g.account_arc = None;
        g.key_arc = None;
    }
    if file.exists() {
        let _ = std::fs::remove_file(file);
    }
    emit(AppEvent::AccountsChanged);
}

// ============ Account Data ============

const VALID_SUBSCRIPTION_TYPES: &[&str] = &[
    "Free", "Pro", "Pro_Plus", "Pro_Max", "Power", "Teams", "Student",
];

fn align_subscription_types(data: &mut AccountStoreData) -> bool {
    let mut changed = false;
    for account in &mut data.accounts {
        if let Some(title) = account.subscription.title.as_deref() {
            if !title.is_empty() {
                let next = normalize_subscription_type(title);
                if next != account.subscription.sub_type {
                    account.subscription.sub_type = next;
                    changed = true;
                }
                continue;
            }
        }
        if !VALID_SUBSCRIPTION_TYPES.contains(&account.subscription.sub_type.as_str()) {
            account.subscription.sub_type = "Free".to_string();
            changed = true;
        }
    }
    changed
}

pub fn get_account_data_arc() -> Arc<AccountStoreData> {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    if g.account_arc.is_none() {
        let schema = g.snapshot.as_mut().unwrap();
        let changed = align_subscription_types(&mut schema.account_data);
        let arc = Arc::new(schema.account_data.clone());
        g.account_arc = Some(arc);
        drop(g);
        if changed {
            mark_dirty_and_schedule();
        }
        return runtime().read().unwrap().account_arc.as_ref().unwrap().clone();
    }
    g.account_arc.as_ref().unwrap().clone()
}

pub fn get_account_data() -> AccountStoreData {
    (*get_account_data_arc()).clone()
}

pub fn view_account_data() -> AccountStoreData {
    get_account_data()
}

pub fn set_account_data(data: AccountStoreData) {
    let refused = {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if g.load_failed_lock {
            true
        } else {
            let arc = Arc::new(data.clone());
            g.snapshot.as_mut().unwrap().account_data = data;
            g.account_arc = Some(arc);
            false
        }
    };
    if refused {
        log(
            "error",
            "[Store] 拒绝写入 accountData：现有主库加载失败处于保护锁定状态",
        );
        return;
    }
    mark_dirty_and_schedule();
    emit(AppEvent::AccountsChanged);
}

pub fn delete_account_data(ids: &[String]) -> (AccountStoreData, usize) {
    let remove: std::collections::HashSet<&str> =
        ids.iter().map(String::as_str).filter(|s| !s.is_empty()).collect();
    let mut current = get_account_data();
    if remove.is_empty() {
        return (current, 0);
    }
    let before = current.accounts.len();
    current
        .accounts
        .retain(|a| !remove.contains(a.id.as_str()));
    let removed = before - current.accounts.len();
    if removed == 0 {
        return (current, 0);
    }
    if let Some(active) = current.active_account_id.as_deref() {
        if remove.contains(active) {
            current.active_account_id = None;
        }
    }
    set_account_data(current.clone());
    (current, removed)
}

// ============ Settings ============

fn is_valid_hex_color(c: &str) -> bool {
    let b = c.as_bytes();
    b.len() == 7 && b[0] == b'#' && b[1..].iter().all(|ch| ch.is_ascii_hexdigit())
}

pub fn get_settings() -> AppSettings {
    let raw_val = {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        g.snapshot.as_ref().unwrap().settings.clone()
    };

    let mut obj = raw_val.as_object().cloned().unwrap_or_default();
    let dark_mode = obj.remove("darkMode");
    let has_theme_mode = obj.contains_key("themeMode");
    let has_language = obj.contains_key("language");
    let has_any_existing_setting = !obj.is_empty();
    let has_cloud_enabled = obj.contains_key("cloudEnabled");

    let mut base = serde_json::to_value(AppSettings::default())
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    for (k, v) in obj {
        if !v.is_null() {
            base.insert(k, v);
        }
    }

    let mut merged: AppSettings = serde_json::from_value(Value::Object(base)).unwrap_or_default();
    if !has_theme_mode {
        if let Some(Value::Bool(dark)) = dark_mode {
            merged.theme_mode = if dark { "dark" } else { "light" }.to_string();
        }
    }
    if !is_valid_hex_color(&merged.primary_color) {
        merged.primary_color = DEFAULT_PRIMARY_COLOR.to_string();
    }
    if merged.kiro_ide_version == LEGACY_DEFAULT_KIRO_IDE_VERSION
        && merged.aws_sdk_version == LEGACY_DEFAULT_AWS_SDK_VERSION
    {
        merged.kiro_ide_version = DEFAULT_KIRO_IDE_VERSION.to_string();
        merged.aws_sdk_version = DEFAULT_AWS_SDK_VERSION.to_string();
    }
    if (has_any_existing_setting && !has_language)
        || !crate::i18n::is_language_setting(&merged.language)
    {
        merged.language = "zh-CN".to_string();
    }
    if !matches!(merged.key_usage_api_type.as_str(), "management" | "rest" | "cbor") {
        merged.key_usage_api_type = "management".to_string();
    }
    merged.batch_concurrency = merged.batch_concurrency.clamp(1, 20);
    // Normalize cloud URL & custom history
    let origin = normalize_cloud_origin(&merged.cloud_url);
    if !has_cloud_enabled {
        merged.cloud_enabled = true;
        merged.cloud_url = origin.unwrap_or_else(|| DEFAULT_CLOUD_URL.to_string());
    } else {
        merged.cloud_url = origin.unwrap_or_else(|| DEFAULT_CLOUD_URL.to_string());
    }
    merged.cloud_custom_urls = normalize_cloud_history(&merged.cloud_custom_urls, &merged.cloud_url);
    merged
        .cloud_custom_modes
        .retain(|k, v| merged.cloud_custom_urls.contains(k) && matches!(v.as_str(), "relay" | "direct"));
    merged
}

pub fn normalize_cloud_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return None;
    }
    if !trimmed.to_ascii_lowercase().starts_with("https://") {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() || parsed.port() == Some(0) {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return None;
    }
    if parsed.path() != "/" && !parsed.path().is_empty() {
        return None;
    }
    Some(parsed.origin().ascii_serialization())
}

fn is_cloud_preset(origin: &str) -> bool {
    CLOUD_PRESETS.iter().any(|(u, _)| *u == origin)
}

pub fn normalize_cloud_history(list: &[String], active: &str) -> Vec<String> {
    let mut out = Vec::new();
    for item in std::iter::once(active).chain(list.iter().map(String::as_str)) {
        if let Some(norm) = normalize_cloud_origin(item) {
            if !is_cloud_preset(&norm) && !out.contains(&norm) {
                out.push(norm);
                if out.len() >= 20 {
                    break;
                }
            }
        }
    }
    out
}

pub fn confirm_cloud(choice: &CloudConfirmation, mode: &str) -> Result<AppSettings, String> {
    let current = get_settings();
    let origin = normalize_cloud_origin(&choice.origin)
        .ok_or_else(|| "无效的云端转发地址".to_string())?;
    if !is_cloud_preset(&origin) && !current.cloud_custom_urls.contains(&origin) {
        return Err("未知的云端转发地址".to_string());
    }
    let consent = CloudConsent {
        protocol: "kiro-tls-v1".to_string(),
        origin: origin.clone(),
        mode: mode.to_string(),
    };
    let patch = serde_json::json!({
        "cloudEnabled": true,
        "cloudUrl": origin,
        "cloudConsent": consent,
    });
    Ok(set_settings(patch))
}

pub fn upsert_custom_cloud_url(
    raw_url: &str,
    mode: &str,
    replace_existing: Option<&str>,
) -> Result<AppSettings, String> {
    let norm = normalize_cloud_origin(raw_url)
        .ok_or_else(|| "请输入有效的 HTTPS 源地址（如 https://relay.example.com）".to_string())?;
    if is_cloud_preset(&norm) {
        return Err("不能添加官方预设地址".to_string());
    }
    let current = get_settings();
    let mut urls = current.cloud_custom_urls.clone();
    let mut modes = current.cloud_custom_modes.clone();
    if let Some(old) = replace_existing {
        let old_norm = normalize_cloud_origin(old).unwrap_or_else(|| old.to_string());
        if old_norm != norm && urls.contains(&norm) {
            return Err("该自定义地址已存在".to_string());
        }
        if let Some(pos) = urls.iter().position(|u| u == &old_norm) {
            urls[pos] = norm.clone();
        } else if !urls.contains(&norm) {
            urls.insert(0, norm.clone());
        }
        modes.remove(&old_norm);
        modes.insert(norm.clone(), if mode == "direct" { "direct" } else { "relay" }.to_string());
        let mut patch = serde_json::json!({
            "cloudCustomUrls": urls,
            "cloudCustomModes": modes,
        });
        if current.cloud_url == old_norm {
            patch.as_object_mut().unwrap().insert("cloudUrl".to_string(), Value::String(norm));
        }
        return Ok(set_settings(patch));
    }
    if urls.contains(&norm) {
        return Err("该自定义地址已存在".to_string());
    }
    urls.insert(0, norm.clone());
    modes.insert(norm, if mode == "direct" { "direct" } else { "relay" }.to_string());
    Ok(set_settings(serde_json::json!({
        "cloudCustomUrls": urls,
        "cloudCustomModes": modes,
    })))
}

pub fn delete_custom_cloud_url(raw_url: &str) -> AppSettings {
    let current = get_settings();
    let target = normalize_cloud_origin(raw_url).unwrap_or_else(|| raw_url.to_string());
    let mut urls = current.cloud_custom_urls.clone();
    urls.retain(|u| u != &target);
    let mut modes = current.cloud_custom_modes.clone();
    modes.remove(&target);
    let mut patch = serde_json::json!({
        "cloudCustomUrls": urls,
        "cloudCustomModes": modes,
    });
    if current.cloud_url == target {
        let obj = patch.as_object_mut().unwrap();
        obj.insert("cloudUrl".to_string(), Value::String(DEFAULT_CLOUD_URL.to_string()));
        obj.insert("cloudEnabled".to_string(), Value::Bool(false));
    }
    set_settings(patch)
}

pub fn set_settings(patch: Value) -> AppSettings {
    let current = get_settings();
    let mut base = serde_json::to_value(current)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    if let Some(patch_obj) = patch.as_object() {
        for (k, v) in patch_obj {
            if !v.is_null() {
                base.insert(k.clone(), v.clone());
            }
        }
    }
    base.remove("darkMode");
    let next_val = Value::Object(base);
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if !g.load_failed_lock {
            g.snapshot.as_mut().unwrap().settings = next_val;
        }
    }
    mark_dirty_and_schedule();
    get_settings()
}

// ============ Key Gateway Data ============

fn normalize_key_data(mut data: KeyGatewayData) -> KeyGatewayData {
    let fallback_region = if data.region.trim().is_empty() {
        DEFAULT_REGION.to_string()
    } else {
        data.region.trim().to_string()
    };
    data.region = fallback_region.clone();
    if data.ports.krs == 0 || data.ports.cps == 0 {
        data.ports = crate::types::GatewayPorts::default();
    }
    for entry in &mut data.keys {
        if entry.region.trim().is_empty() {
            entry.region = fallback_region.clone();
        }
    }
    let valid_active = data.enabled
        && data
            .active_key_id
            .as_deref()
            .map(|id| data.keys.iter().any(|k| k.id == id))
            .unwrap_or(false);
    if !valid_active {
        data.active_key_id = None;
    }
    data
}

pub fn get_key_data_arc() -> Arc<KeyGatewayData> {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    if g.key_arc.is_none() {
        let normalized = normalize_key_data(g.snapshot.as_ref().unwrap().key_data.clone());
        g.key_arc = Some(Arc::new(normalized));
    }
    g.key_arc.as_ref().unwrap().clone()
}

pub fn get_key_data() -> KeyGatewayData {
    (*get_key_data_arc()).clone()
}

pub fn view_key_data() -> KeyGatewayData {
    get_key_data()
}

pub fn set_key_data(mut data: KeyGatewayData) {
    if !data.enabled {
        data.active_key_id = None;
    }
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if g.load_failed_lock {
            return;
        }
        let arc = Arc::new(normalize_key_data(data.clone()));
        g.snapshot.as_mut().unwrap().key_data = data;
        g.key_arc = Some(arc);
    }
    mark_dirty_and_schedule();
}

// ============ Proxy Config, Keys, Models, Backups ============

fn migrate_proxy_defaults() {
    let (need_require, need_payload, raw_cfg, locked) = {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        let s = g.snapshot.as_ref().unwrap();
        (
            !s.proxy_require_key_default,
            !s.proxy_payload_default153600,
            s.proxy_config.clone(),
            g.load_failed_lock,
        )
    };
    if locked || (!need_require && !need_payload) {
        return;
    }
    let mut obj = raw_cfg.as_object().cloned().unwrap_or_default();
    let mut changed = false;
    if need_require && obj.get("requireApiKey") == Some(&Value::Bool(false)) {
        obj.insert("requireApiKey".to_string(), Value::Bool(true));
        changed = true;
    }
    if need_payload && obj.get("payloadLimitKB").and_then(|v| v.as_u64()) == Some(900) {
        obj.remove("payloadLimitKB");
        changed = true;
    }
    {
        let mut g = runtime().write().unwrap();
        let s = g.snapshot.as_mut().unwrap();
        if changed {
            s.proxy_config = Value::Object(obj);
        }
        s.proxy_require_key_default = true;
        s.proxy_payload_default153600 = true;
    }
    mark_dirty_and_schedule();
}

pub fn get_proxy_config() -> ProxyConfig {
    migrate_proxy_defaults();
    let raw = {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        g.snapshot.as_ref().unwrap().proxy_config.clone()
    };

    let mut obj = raw.as_object().cloned().unwrap_or_default();
    let legacy_account_id = obj
        .remove("accountId")
        .and_then(|v| v.as_str().map(|s| s.to_string()));
    let legacy_pool_ids: Vec<String> = obj
        .remove("poolIds")
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| v.as_str().map(|s| s.to_string()))
        .collect();

    let mut base = serde_json::to_value(ProxyConfig::default())
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    for (k, v) in obj {
        if !v.is_null() {
            base.insert(k, v);
        }
    }

    let mut cfg: ProxyConfig = serde_json::from_value(Value::Object(base)).unwrap_or_default();
    cfg.model_mode = "client".to_string();
    match cfg.account_mode.as_str() {
        "single" => {
            cfg.account_mode = "selected".to_string();
            if cfg.account_ids.is_empty() {
                if let Some(id) = legacy_account_id {
                    if !id.is_empty() {
                        cfg.account_ids = vec![id];
                    }
                }
            }
        }
        "roundRobin" => {
            if !legacy_pool_ids.is_empty() && cfg.account_ids.is_empty() {
                cfg.account_mode = "selected".to_string();
                cfg.account_ids = legacy_pool_ids;
            }
        }
        "group" | "selected" => {}
        _ => cfg.account_mode = "roundRobin".to_string(),
    }
    if cfg.account_source != "apiKey" {
        cfg.account_source = "account".to_string();
    }
    cfg
}

pub fn save_proxy_config(patch: Value) -> ProxyConfig {
    let current = get_proxy_config();
    let mut base = serde_json::to_value(current)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    if let Some(patch_obj) = patch.as_object() {
        for (k, v) in patch_obj {
            if !v.is_null() {
                base.insert(k.clone(), v.clone());
            }
        }
    }
    base.remove("accountId");
    base.remove("poolIds");
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if !g.load_failed_lock {
            g.snapshot.as_mut().unwrap().proxy_config = Value::Object(base);
        }
    }
    mark_dirty_and_schedule();
    get_proxy_config()
}

pub fn take_legacy_proxy_usage() -> (Vec<ProxyAccountUsage>, HashMap<String, ProxyKeyUsage>) {
    let (accounts, keys, had_legacy) = {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        let s = g.snapshot.as_mut().unwrap();
        let had = s.proxy_usage.is_some() || s.proxy_key_usage.is_some();
        let acc = s.proxy_usage.take().unwrap_or_default();
        let k = s.proxy_key_usage.take().unwrap_or_default();
        (acc, k, had)
    };
    if had_legacy {
        mark_dirty_and_schedule();
    }
    (accounts, keys)
}

pub fn get_proxy_api_keys() -> Vec<ProxyApiKey> {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    g.snapshot.as_ref().unwrap().proxy_api_keys.clone()
}

pub fn set_proxy_api_keys(keys: Vec<ProxyApiKey>) {
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if !g.load_failed_lock {
            g.snapshot.as_mut().unwrap().proxy_api_keys = keys;
        }
    }
    mark_dirty_and_schedule();
}

pub fn get_proxy_models() -> Option<ProxyModelCache> {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    let m = g.snapshot.as_ref().unwrap().proxy_models.clone()?;
    if m.models.is_empty() {
        None
    } else {
        Some(m)
    }
}

pub fn set_proxy_models(cache: ProxyModelCache) {
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if !g.load_failed_lock {
            g.snapshot.as_mut().unwrap().proxy_models = Some(cache);
        }
    }
    mark_dirty_and_schedule();
}

pub fn get_proxy_codex_template() -> Option<Map<String, Value>> {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    g.snapshot.as_ref().unwrap().proxy_codex_template.clone()
}

pub fn set_proxy_codex_template(template: Option<Map<String, Value>>) {
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if !g.load_failed_lock {
            g.snapshot.as_mut().unwrap().proxy_codex_template = template;
        }
    }
    mark_dirty_and_schedule();
}

pub fn proxy_client_backup_targets() -> Vec<String> {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    g.snapshot
        .as_ref()
        .unwrap()
        .proxy_client_backups
        .keys()
        .cloned()
        .collect()
}

pub fn get_proxy_client_backup(target: &str) -> Option<ProxyClientBackup> {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    g.snapshot
        .as_ref()
        .unwrap()
        .proxy_client_backups
        .get(target)
        .cloned()
}

pub fn set_proxy_client_backup(target: &str, backup: Option<ProxyClientBackup>) {
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if g.load_failed_lock {
            return;
        }
        let map = &mut g.snapshot.as_mut().unwrap().proxy_client_backups;
        if let Some(b) = backup {
            map.insert(target.to_string(), b);
        } else {
            map.remove(target);
        }
    }
    mark_dirty_and_schedule();
}

pub fn get_proxy_client_paths() -> HashMap<String, String> {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    g.snapshot.as_ref().unwrap().proxy_client_paths.clone()
}

pub fn set_proxy_client_path(target: &str, value: Option<String>) {
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if g.load_failed_lock {
            return;
        }
        let map = &mut g.snapshot.as_mut().unwrap().proxy_client_paths;
        if let Some(v) = value.filter(|s| !s.is_empty()) {
            map.insert(target.to_string(), v);
        } else {
            map.remove(target);
        }
    }
    mark_dirty_and_schedule();
}

pub fn get_kiro_cli_env_backup() -> Option<KiroCliEnvBackup> {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    g.snapshot.as_ref().unwrap().kiro_cli_env_backup.clone()
}

pub fn set_kiro_cli_env_backup(backup: Option<KiroCliEnvBackup>) {
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if !g.load_failed_lock {
            g.snapshot.as_mut().unwrap().kiro_cli_env_backup = backup;
        }
    }
    mark_dirty_and_schedule();
}

pub fn get_machine_id_backup() -> Option<MachineIdBackup> {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    g.snapshot.as_ref().unwrap().machine_id_backup.clone()
}

pub fn set_machine_id_backup(backup: Option<MachineIdBackup>) {
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if !g.load_failed_lock {
            g.snapshot.as_mut().unwrap().machine_id_backup = backup;
        }
    }
    mark_dirty_and_schedule();
}

pub fn get_shell_approve_backup() -> Option<ShellApproveBackup> {
    let raw = {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        g.snapshot.as_ref().unwrap().shell_approve_backup.clone()?
    };
    let obj = raw.as_object()?;
    if let Some(content) = obj.get("content").and_then(|v| v.as_str()) {
        if !obj.contains_key("yaml") && !obj.contains_key("settings") {
            return Some(ShellApproveBackup {
                saved_at: obj
                    .get("savedAt")
                    .and_then(|v| v.as_i64())
                    .unwrap_or_else(crate::utils::now_ms),
                yaml: Some(ShellApproveYamlBackup {
                    existed: obj.get("existed").and_then(|v| v.as_bool()).unwrap_or(false),
                    content: content.to_string(),
                }),
                settings: None,
            });
        }
    }
    if !obj.contains_key("yaml") && !obj.contains_key("settings") {
        return None;
    }
    serde_json::from_value(raw).ok()
}

pub fn set_shell_approve_backup(backup: Option<ShellApproveBackup>) {
    let val = backup.and_then(|b| serde_json::to_value(b).ok());
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if !g.load_failed_lock {
            g.snapshot.as_mut().unwrap().shell_approve_backup = val;
        }
    }
    mark_dirty_and_schedule();
}

// ============ Proxy Client Connection Ownership ============

pub fn get_proxy_client_connection(target: &str) -> Option<ProxyClientConnection> {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    g.snapshot
        .as_ref()
        .unwrap()
        .proxy_client_connections
        .get(target)
        .cloned()
}

pub fn set_proxy_client_connection(target: &str, connection: Option<ProxyClientConnection>) {
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if g.load_failed_lock {
            return;
        }
        let map = &mut g.snapshot.as_mut().unwrap().proxy_client_connections;
        if let Some(conn) = connection {
            map.insert(target.to_string(), conn);
        } else {
            map.remove(target);
        }
    }
    mark_dirty_and_schedule();
}

// ============ API Relay Providers, Keys & Server Config ============

pub fn has_relay_providers() -> bool {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    !g.snapshot.as_ref().unwrap().relay_providers.is_empty()
}

pub fn get_relay_providers() -> Vec<RelayProvider> {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    g.snapshot.as_ref().unwrap().relay_providers.clone()
}

pub fn get_relay_provider(id: &str) -> Option<RelayProvider> {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    g.snapshot
        .as_ref()
        .unwrap()
        .relay_providers
        .iter()
        .find(|p| p.id == id)
        .cloned()
}

pub fn current_relay_provider() -> Option<RelayProvider> {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    let snap = g.snapshot.as_ref().unwrap();
    let cur = snap.relay_current_id.as_deref()?;
    snap.relay_providers.iter().find(|p| p.id == cur).cloned()
}

pub fn set_relay_providers(providers: Vec<RelayProvider>) {
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if !g.load_failed_lock {
            g.snapshot.as_mut().unwrap().relay_providers = providers;
        }
    }
    mark_dirty_and_schedule();
}

pub fn get_relay_state() -> RelayState {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    let snap = g.snapshot.as_ref().unwrap();
    let current_id = snap
        .relay_current_id
        .clone()
        .filter(|id| snap.relay_providers.iter().any(|p| &p.id == id));
    RelayState {
        providers: snap.relay_providers.clone(),
        current_id,
    }
}

pub fn set_relay_current_id(id: Option<String>) {
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if !g.load_failed_lock {
            g.snapshot.as_mut().unwrap().relay_current_id = id;
        }
    }
    mark_dirty_and_schedule();
}

pub fn get_relay_server_config() -> RelayServerConfig {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    let mut cfg = g.snapshot.as_ref().unwrap().relay_server_config.clone();
    if cfg.port == 0 {
        cfg.port = crate::types::DEFAULT_RELAY_SERVER_PORT;
    }
    cfg
}

pub fn save_relay_server_config(config: RelayServerConfig) {
    {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        if !g.load_failed_lock {
            g.snapshot.as_mut().unwrap().relay_server_config = config;
        }
    }
    mark_dirty_and_schedule();
}

pub fn relay_client_key(target: &str) -> String {
    let mut created = None;
    let key = {
        let mut g = runtime().write().unwrap();
        ensure_loaded_locked(&mut g);
        let keys = &mut g.snapshot.as_mut().unwrap().relay_client_keys;
        if let Some(existing) = keys.get(target).filter(|s| !s.is_empty()) {
            existing.clone()
        } else {
            let mut raw = [0u8; 24];
            rand::thread_rng().fill_bytes(&mut raw);
            let k = format!("sk-kml-relay-{}", hex::encode(raw));
            keys.insert(target.to_string(), k.clone());
            created = Some(k.clone());
            k
        }
    };
    if created.is_some() {
        mark_dirty_and_schedule();
    }
    key
}

pub fn peek_relay_client_key(target: &str) -> String {
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    g.snapshot
        .as_ref()
        .unwrap()
        .relay_client_keys
        .get(target)
        .cloned()
        .unwrap_or_default()
}

pub fn relay_target_of_key(key: &str) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    let mut g = runtime().write().unwrap();
    ensure_loaded_locked(&mut g);
    g.snapshot
        .as_ref()
        .unwrap()
        .relay_client_keys
        .iter()
        .find(|(_, v)| v.as_str() == key)
        .map(|(k, _)| k.clone())
}
