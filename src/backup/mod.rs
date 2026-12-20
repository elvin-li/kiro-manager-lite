pub mod scheduler;

use crate::store::aux::{
    aux_path, clear_aux_store, read_aux_checked, restore_aux_raw_bytes, update_aux_object,
    AuxReadResult,
};
use crate::store::{
    apply_store_mutation_atomic, decrypt_store_bytes_in_dir, encrypt_store_bytes_in_dir,
    flush_store_result, get_account_data, get_backup_dir, get_data_dir, get_key_data,
    get_proxy_api_keys, get_proxy_config, is_load_failed_locked, reset_store_data,
    snapshot_store_schema, StoreSchema, PRE_RUST_STORE_COPY, PRE_UPGRADE_STORE_COPY,
};
use crate::types::{
    Account, AccountGroup, AccountStoreData, DataBackupSummary, KeyEntry, ProxyApiKey, ProxyConfig,
};
use crate::utils::{local_iso, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::Path;

pub const BACKUP_FORMAT: &str = "kiro-manager-lite-data";
pub const BACKUP_SCHEMA_VERSION: i64 = 1;

const USAGE_HISTORY_STORE: &str = "kiro-usage-history";
const GATEWAY_HISTORY_STORE: &str = "kiro-gateway-history";
const AUX_STORES: &[&str] = &[
    USAGE_HISTORY_STORE,
    GATEWAY_HISTORY_STORE,
    "kiro-proxy-logs",
    "kiro-proxy-usage",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataFile {
    pub format: String,
    #[serde(default = "default_schema_version")]
    pub schema_version: i64,
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub exported_at: i64,
    #[serde(default)]
    pub exported_at_text: String,
    #[serde(default)]
    pub platform: String,
    pub sections: Map<String, Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_schema_version() -> i64 {
    BACKUP_SCHEMA_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupSummary {
    pub exported_at: i64,
    pub app_version: String,
    pub newer_schema: bool,
    pub accounts: Option<usize>,
    pub api_keys: Option<usize>,
    pub proxy_keys: Option<usize>,
    pub usage_history: bool,
}

impl BackupSummary {
    pub fn into_data_backup_summary(self, file: String) -> DataBackupSummary {
        DataBackupSummary {
            file,
            exported_at: self.exported_at,
            app_version: self.app_version,
            newer_schema: self.newer_schema,
            accounts: self.accounts,
            api_keys: self.api_keys,
            proxy_keys: self.proxy_keys,
            usage_history: self.usage_history,
        }
    }
}

fn platform_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else {
        "linux"
    }
}

/// 生成导出内容（格式化的 JSON 文本）；主库锁定、保存失败或辅助库损坏时返回错误
pub fn build_backup_result() -> Result<String, String> {
    if is_load_failed_locked() {
        return Err("主库处于加载失败只读锁定状态，拒绝生成备份".to_string());
    }
    flush_store_result().map_err(|e| format!("保存主库失败，已取消备份：{e}"))?;

    let account_usage_history = match read_aux_checked(USAGE_HISTORY_STORE) {
        AuxReadResult::Corrupt(e) => {
            return Err(format!("辅助库 {USAGE_HISTORY_STORE} 已损坏，已取消备份：{e}"));
        }
        AuxReadResult::Missing => json!({}),
        AuxReadResult::Ok(root) => root
            .get("history")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| json!({})),
    };
    let (totals, points) = match read_aux_checked(GATEWAY_HISTORY_STORE) {
        AuxReadResult::Corrupt(e) => {
            return Err(format!(
                "辅助库 {GATEWAY_HISTORY_STORE} 已损坏，已取消备份：{e}"
            ));
        }
        AuxReadResult::Missing => (json!({}), json!({})),
        AuxReadResult::Ok(root) => (
            root.get("totals")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({})),
            root.get("points")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({})),
        ),
    };

    let at = now_ms();
    let key_data = get_key_data();
    let proxy_config = get_proxy_config();
    let default_key = proxy_config.api_key.trim().to_string();

    let default_key_val = if default_key.is_empty() {
        Value::Null
    } else {
        json!({
            "key": default_key,
            "name": proxy_config.default_key_name,
            "creditLimit": proxy_config.default_key_credit_limit,
        })
    };

    let mut sections = Map::new();
    sections.insert(
        "accounts".to_string(),
        serde_json::to_value(get_account_data()).map_err(|e| format!("序列化账号数据失败：{e}"))?,
    );
    sections.insert(
        "apiKeys".to_string(),
        json!({
            "keys": key_data.keys,
            "groups": key_data.groups.unwrap_or_default(),
        }),
    );
    sections.insert("accountUsageHistory".to_string(), account_usage_history);
    sections.insert(
        "apiKeyUsageHistory".to_string(),
        json!({
            "totals": totals,
            "points": points,
        }),
    );
    sections.insert(
        "proxyApiKeys".to_string(),
        json!({
            "defaultKey": default_key_val,
            "keys": get_proxy_api_keys(),
        }),
    );

    let file = DataFile {
        format: BACKUP_FORMAT.to_string(),
        schema_version: BACKUP_SCHEMA_VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        exported_at: at,
        exported_at_text: local_iso(at),
        platform: platform_name().to_string(),
        sections,
        extra: Map::new(),
    };

    let mut out = serde_json::to_string_pretty(&file).map_err(|e| format!("序列化备份失败：{e}"))?;
    out.push('\n');
    Ok(out)
}

/// 生成导出内容（格式化的 JSON 文本）
pub fn build_backup() -> String {
    build_backup_result().unwrap_or_else(|_| "{}".to_string())
}

fn migrate(file: DataFile) -> DataFile {
    file
}

/// 使用本机主库密钥加密备份 JSON 内容（KMLR2 格式）
pub fn encrypt_backup_bytes(json_text: &str) -> Result<Vec<u8>, String> {
    encrypt_store_bytes_in_dir(&get_data_dir(), json_text.as_bytes())
}

/// 解析并校验备份字节流：自动兼容 KMLR2/KMLR1/旧版加密自动备份与明文手动导出 JSON
pub fn parse_backup_bytes(raw: &[u8]) -> Result<DataFile, String> {
    let looks_encrypted = raw.starts_with(b"KMLR2")
        || raw.starts_with(b"KMLR1")
        || (raw.len() > 17 && raw[16] == b':');
    if looks_encrypted {
        match decrypt_store_bytes_in_dir(&get_data_dir(), raw) {
            Ok(decrypted) => return parse_backup(&decrypted),
            Err(decrypt_err) => {
                if !raw.starts_with(b"KMLR2") && !raw.starts_with(b"KMLR1") {
                    if let Ok(text) = std::str::from_utf8(raw) {
                        if let Ok(file) = parse_backup(text) {
                            return Ok(file);
                        }
                    }
                }
                return Err(decrypt_err);
            }
        }
    }
    let text = std::str::from_utf8(raw)
        .map_err(|_| "无法读取该文件：不是有效的 UTF-8 文本，或文件已损坏".to_string())?;
    parse_backup(text)
}

/// 解析并校验导出文件；不是本应用导出的文件一律拒绝
pub fn parse_backup(text: &str) -> Result<DataFile, String> {
    let clean = text.strip_prefix('\u{feff}').unwrap_or(text);
    let raw: Value = serde_json::from_str(clean)
        .map_err(|_| "无法读取该文件：不是有效的 JSON，或文件已损坏".to_string())?;

    let Some(obj) = raw.as_object() else {
        return Err("该文件不是 Kiro Manager Lite 导出的数据文件".to_string());
    };
    if obj.get("format").and_then(|v| v.as_str()) != Some(BACKUP_FORMAT)
        || !obj.get("sections").map(Value::is_object).unwrap_or(false)
    {
        return Err("该文件不是 Kiro Manager Lite 导出的数据文件".to_string());
    }

    let mut file: DataFile = serde_json::from_value(raw)
        .map_err(|_| "该文件不是 Kiro Manager Lite 导出的数据文件".to_string())?;
    if file.schema_version <= 0 {
        file.schema_version = 1;
    }
    let file = migrate(file);
    parse_validated_sections(&file)?;
    Ok(file)
}

fn array_len(val: Option<&Value>) -> usize {
    val.and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0)
}

pub fn summarize_backup(file: &DataFile) -> BackupSummary {
    let s = &file.sections;
    let accounts = s
        .get("accounts")
        .filter(|v| v.is_object())
        .map(|v| array_len(v.get("accounts")));
    let api_keys = s
        .get("apiKeys")
        .filter(|v| v.is_object())
        .map(|v| array_len(v.get("keys")));
    let proxy_keys = s.get("proxyApiKeys").filter(|v| v.is_object()).map(|v| {
        let list_len = array_len(v.get("keys"));
        let has_default = v
            .get("defaultKey")
            .and_then(|d| d.get("key"))
            .and_then(|k| k.as_str())
            .map(|k| !k.is_empty())
            .unwrap_or(false);
        list_len + usize::from(has_default)
    });
    let usage_history = s
        .get("accountUsageHistory")
        .map(Value::is_object)
        .unwrap_or(false)
        || s.get("apiKeyUsageHistory")
            .map(Value::is_object)
            .unwrap_or(false);

    BackupSummary {
        exported_at: file.exported_at,
        app_version: file.app_version.clone(),
        newer_schema: file.schema_version > BACKUP_SCHEMA_VERSION,
        accounts,
        api_keys,
        proxy_keys,
        usage_history,
    }
}

struct ValidatedAccountSection {
    accounts: Vec<Account>,
    groups: Option<Vec<AccountGroup>>,
    active_account_id: Option<Option<String>>,
    extra: Map<String, Value>,
}

struct ValidatedBackupPatch {
    accounts: Option<ValidatedAccountSection>,
    api_keys: Option<(Vec<KeyEntry>, Vec<AccountGroup>)>,
    account_usage_history: Option<Value>,
    gateway_usage_history: Option<(Value, Value)>,
    proxy_keys: Option<Vec<ProxyApiKey>>,
    default_key_patch: Option<Value>,
}

fn parse_validated_sections(file: &DataFile) -> Result<ValidatedBackupPatch, String> {
    let s = &file.sections;

    let accounts = match s.get("accounts") {
        None | Some(Value::Null) => None,
        Some(val) => {
            let acc_obj = val
                .as_object()
                .ok_or_else(|| "sections.accounts 必须是 JSON 对象".to_string())?;
            let accounts_val = acc_obj
                .get("accounts")
                .filter(|v| v.is_array())
                .ok_or_else(|| "sections.accounts.accounts 必须是数组".to_string())?;
            let parsed_accounts: Vec<Account> = serde_json::from_value(accounts_val.clone())
                .map_err(|e| format!("sections.accounts.accounts 格式无效：{e}"))?;
            let groups = match acc_obj.get("groups") {
                None | Some(Value::Null) => None,
                Some(v) if v.is_array() => Some(
                    serde_json::from_value::<Vec<AccountGroup>>(v.clone())
                        .map_err(|e| format!("sections.accounts.groups 格式无效：{e}"))?,
                ),
                Some(_) => return Err("sections.accounts.groups 必须是数组".to_string()),
            };
            let active_account_id = match acc_obj.get("activeAccountId") {
                None => None,
                Some(Value::Null) => Some(None),
                Some(Value::String(id)) => Some(Some(id.clone())),
                Some(_) => {
                    return Err("sections.accounts.activeAccountId 必须是字符串".to_string());
                }
            };
            if let Some(ver_val) = acc_obj.get("version") {
                if !ver_val.is_null() && ver_val.as_i64().is_none() {
                    return Err("sections.accounts.version 必须是整数".to_string());
                }
            }
            let mut extra = Map::new();
            for (k, v) in acc_obj {
                if !matches!(k.as_str(), "accounts" | "groups" | "activeAccountId" | "version") {
                    extra.insert(k.clone(), v.clone());
                }
            }
            Some(ValidatedAccountSection {
                accounts: parsed_accounts,
                groups,
                active_account_id,
                extra,
            })
        }
    };

    let api_keys = match s.get("apiKeys") {
        None | Some(Value::Null) => None,
        Some(val) => {
            let api_keys_obj = val
                .as_object()
                .ok_or_else(|| "sections.apiKeys 必须是 JSON 对象".to_string())?;
            let keys_val = api_keys_obj
                .get("keys")
                .filter(|v| v.is_array())
                .ok_or_else(|| "sections.apiKeys.keys 必须是数组".to_string())?;
            let keys: Vec<KeyEntry> = serde_json::from_value(keys_val.clone())
                .map_err(|e| format!("sections.apiKeys.keys 格式无效：{e}"))?;
            let groups: Vec<AccountGroup> = match api_keys_obj.get("groups") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) if v.is_array() => serde_json::from_value(v.clone())
                    .map_err(|e| format!("sections.apiKeys.groups 格式无效：{e}"))?,
                Some(_) => return Err("sections.apiKeys.groups 必须是数组".to_string()),
            };
            Some((keys, groups))
        }
    };

    let account_usage_history = match s.get("accountUsageHistory") {
        None | Some(Value::Null) => None,
        Some(val) => {
            if !val.is_object() {
                return Err("sections.accountUsageHistory 必须是 JSON 对象".to_string());
            }
            Some(val.clone())
        }
    };

    let gateway_usage_history = match s.get("apiKeyUsageHistory") {
        None | Some(Value::Null) => None,
        Some(val) => {
            let gw_hist = val
                .as_object()
                .ok_or_else(|| "sections.apiKeyUsageHistory 必须是 JSON 对象".to_string())?;
            let totals = match gw_hist.get("totals") {
                None | Some(Value::Null) => json!({}),
                Some(v) if v.is_object() => v.clone(),
                Some(_) => {
                    return Err("sections.apiKeyUsageHistory.totals 必须是 JSON 对象".to_string());
                }
            };
            let points = match gw_hist.get("points") {
                None | Some(Value::Null) => json!({}),
                Some(v) if v.is_object() => v.clone(),
                Some(_) => {
                    return Err("sections.apiKeyUsageHistory.points 必须是 JSON 对象".to_string());
                }
            };
            Some((totals, points))
        }
    };

    let mut proxy_keys: Option<Vec<ProxyApiKey>> = None;
    let mut default_key_patch: Option<Value> = None;
    if let Some(val) = s.get("proxyApiKeys") {
        if !val.is_null() {
            let proxy_obj = val
                .as_object()
                .ok_or_else(|| "sections.proxyApiKeys 必须是 JSON 对象".to_string())?;
            if let Some(keys_val) = proxy_obj.get("keys") {
                if !keys_val.is_null() {
                    if !keys_val.is_array() {
                        return Err("sections.proxyApiKeys.keys 必须是数组".to_string());
                    }
                    proxy_keys = Some(
                        serde_json::from_value(keys_val.clone())
                            .map_err(|e| format!("sections.proxyApiKeys.keys 格式无效：{e}"))?,
                    );
                }
            }
            default_key_patch = match proxy_obj.get("defaultKey") {
                None => None,
                Some(Value::Null) => Some(json!({
                    "apiKey": "",
                    "defaultKeyName": "",
                    "defaultKeyCreditLimit": 0.0,
                })),
                Some(Value::Object(def_obj)) => {
                    let key_str = def_obj
                        .get("key")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "proxyApiKeys.defaultKey.key 必须是字符串".to_string())?
                        .trim();
                    if key_str.is_empty() {
                        Some(json!({
                            "apiKey": "",
                            "defaultKeyName": "",
                            "defaultKeyCreditLimit": 0.0,
                        }))
                    } else {
                        let mut patch = Map::new();
                        patch.insert("apiKey".to_string(), json!(key_str));
                        if let Some(name_val) = def_obj.get("name") {
                            if !name_val.is_null() {
                                let name = name_val.as_str().ok_or_else(|| {
                                    "proxyApiKeys.defaultKey.name 必须是字符串".to_string()
                                })?;
                                patch.insert("defaultKeyName".to_string(), json!(name));
                            }
                        }
                        if let Some(limit_val) = def_obj.get("creditLimit") {
                            if !limit_val.is_null() {
                                let limit = limit_val
                                    .as_f64()
                                    .filter(|n| n.is_finite())
                                    .ok_or_else(|| {
                                        "proxyApiKeys.defaultKey.creditLimit 必须是有限数字"
                                            .to_string()
                                    })?;
                                patch.insert("defaultKeyCreditLimit".to_string(), json!(limit));
                            }
                        }
                        Some(Value::Object(patch))
                    }
                }
                Some(_) => return Err("proxyApiKeys.defaultKey 格式无效".to_string()),
            };
        }
    }

    Ok(ValidatedBackupPatch {
        accounts,
        api_keys,
        account_usage_history,
        gateway_usage_history,
        proxy_keys,
        default_key_patch,
    })
}

fn read_raw_optional(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("读取辅助库快照失败：{e}")),
    }
}

fn apply_proxy_config_patch_to_schema(schema: &mut StoreSchema, patch: &Value) {
    let current: ProxyConfig =
        serde_json::from_value(schema.proxy_config.clone()).unwrap_or_default();
    let mut base = serde_json::to_value(current)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    if let Some(patch_obj) = patch.as_object() {
        for (k, v) in patch_obj {
            if !v.is_null() {
                if k == "payloadLimitKB" {
                    base.insert("payloadLimitKb".to_string(), v.clone());
                } else {
                    base.insert(k.clone(), v.clone());
                }
            }
        }
    }
    base.remove("accountId");
    base.remove("poolIds");
    schema.proxy_config = Value::Object(base);
}

/// 把备份文件里带有的分区写入本机，未包含的分区保持现状。
/// 严格执行先校验全部候选数据、检查目标库状态、记录快照、原子提交，失败时回滚。
pub fn apply_backup(file: &DataFile) -> Result<(), String> {
    if is_load_failed_locked() {
        return Err("主库处于加载失败只读锁定状态，拒绝导入备份".to_string());
    }

    // 1. 解析并校验全部候选分区（此阶段不对任何 store 做写入）
    let patch = parse_validated_sections(file)?;

    // 2. 前置检查要写入的辅助库是否损坏锁定
    if patch.account_usage_history.is_some()
        && matches!(read_aux_checked(USAGE_HISTORY_STORE), AuxReadResult::Corrupt(_))
    {
        return Err(format!(
            "辅助库 {USAGE_HISTORY_STORE} 已损坏并锁定只读，拒绝导入备份"
        ));
    }
    if patch.gateway_usage_history.is_some()
        && matches!(
            read_aux_checked(GATEWAY_HISTORY_STORE),
            AuxReadResult::Corrupt(_)
        )
    {
        return Err(format!(
            "辅助库 {GATEWAY_HISTORY_STORE} 已损坏并锁定只读，拒绝导入备份"
        ));
    }

    // 3. 记录回滚快照
    let prev_main = snapshot_store_schema()?;
    let prev_usage_hist = if patch.account_usage_history.is_some() {
        read_raw_optional(&aux_path(USAGE_HISTORY_STORE))?
    } else {
        None
    };
    let prev_gw_hist = if patch.gateway_usage_history.is_some() {
        read_raw_optional(&aux_path(GATEWAY_HISTORY_STORE))?
    } else {
        None
    };

    let next_accounts: Option<AccountStoreData> = match patch.accounts {
        Some(acc_patch) => {
            let mut merged = serde_json::to_value(&prev_main.account_data)
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            for (k, v) in acc_patch.extra {
                merged.insert(k, v);
            }
            merged.insert(
                "accounts".to_string(),
                serde_json::to_value(acc_patch.accounts).map_err(|e| e.to_string())?,
            );
            if let Some(active_opt) = acc_patch.active_account_id {
                merged.insert(
                    "activeAccountId".to_string(),
                    match active_opt {
                        Some(id) => Value::String(id),
                        None => Value::Null,
                    },
                );
            }
            if let Some(groups) = acc_patch.groups {
                merged.insert(
                    "groups".to_string(),
                    serde_json::to_value(groups).map_err(|e| e.to_string())?,
                );
            } else if !merged.get("groups").map(Value::is_array).unwrap_or(false) {
                merged.insert("groups".to_string(), json!([]));
            }
            merged.insert("version".to_string(), json!(prev_main.account_data.version));
            Some(serde_json::from_value(Value::Object(merged)).map_err(|e| e.to_string())?)
        }
        None => None,
    };

    // 4. 原子提交主库变更（失败则内存与磁盘均未改变）
    let touches_main = next_accounts.is_some()
        || patch.api_keys.is_some()
        || patch.proxy_keys.is_some()
        || patch.default_key_patch.is_some();
    if touches_main {
        let api_keys = patch.api_keys;
        let proxy_keys = patch.proxy_keys;
        let default_key_patch = patch.default_key_patch;
        apply_store_mutation_atomic(|schema| {
            if let Some(accounts) = next_accounts {
                schema.account_data = accounts;
            }
            if let Some((keys, groups)) = api_keys {
                schema.key_data.keys = keys;
                schema.key_data.groups = Some(groups);
            }
            if let Some(keys) = proxy_keys {
                schema.proxy_api_keys = keys;
            }
            if let Some(dk_patch) = default_key_patch {
                apply_proxy_config_patch_to_schema(schema, &dk_patch);
            }
        })?;
    }

    // 5. 提交辅助库变更；任一失败则回滚已写入的辅助库和主库
    let mut wrote_usage_hist = false;
    if let Some(hist) = patch.account_usage_history {
        if let Err(e) = update_aux_object(USAGE_HISTORY_STORE, |map| {
            map.insert("history".to_string(), hist);
        }) {
            if touches_main {
                let _ = apply_store_mutation_atomic(|s| *s = prev_main);
            }
            return Err(format!("写入用量历史失败，已回滚：{e}"));
        }
        wrote_usage_hist = true;
    }

    if let Some((totals, points)) = patch.gateway_usage_history {
        if let Err(e) = update_aux_object(GATEWAY_HISTORY_STORE, |map| {
            map.insert("totals".to_string(), totals);
            map.insert("points".to_string(), points);
        }) {
            if wrote_usage_hist {
                let _ = restore_aux_raw_bytes(USAGE_HISTORY_STORE, prev_usage_hist.as_deref());
            }
            if touches_main {
                let _ = apply_store_mutation_atomic(|s| *s = prev_main);
            }
            return Err(format!("写入 API Key 用量历史失败，已回滚：{e}"));
        }
    }

    let _ = prev_gw_hist;
    Ok(())
}

/// 清除全部本机数据：主库、辅助库、备份目录、内置浏览器登录目录、升级备份副本
pub fn wipe_local_data() {
    scheduler::clear_backup_state();
    reset_store_data();
    for name in AUX_STORES {
        clear_aux_store(name);
    }
    clear_aux_store("kiro-refresh-task-log");

    let data_dir = get_data_dir();
    for dir in [get_backup_dir(), data_dir.join("login-browser")] {
        if dir.exists() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    for copy_name in [PRE_UPGRADE_STORE_COPY, PRE_RUST_STORE_COPY] {
        let copy_path = data_dir.join(format!("{copy_name}.json"));
        if copy_path.exists() {
            let _ = std::fs::remove_file(copy_path);
        }
    }
}
