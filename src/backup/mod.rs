pub mod scheduler;

use crate::store::aux::{clear_aux_store, read_aux_field, set_aux_field};
use crate::store::{
    decrypt_store_bytes_in_dir, encrypt_store_bytes_in_dir, flush_store, flush_store_result,
    get_account_data, get_backup_dir, get_data_dir, get_key_data, get_proxy_api_keys,
    get_proxy_config, reset_store_data, save_proxy_config, set_account_data, set_key_data,
    set_proxy_api_keys, PRE_RUST_STORE_COPY, PRE_UPGRADE_STORE_COPY,
};
use crate::types::{AccountGroup, AccountStoreData, DataBackupSummary, KeyEntry, ProxyApiKey};
use crate::utils::{local_iso, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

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

/// 生成导出内容（格式化的 JSON 文本）
pub fn build_backup() -> String {
    flush_store();
    let at = now_ms();
    let key_data = get_key_data();
    let proxy_config = get_proxy_config();
    let default_key = proxy_config.api_key.trim().to_string();

    let account_usage_history =
        read_aux_field::<Value>(USAGE_HISTORY_STORE, "history").unwrap_or_else(|| json!({}));
    let totals =
        read_aux_field::<Value>(GATEWAY_HISTORY_STORE, "totals").unwrap_or_else(|| json!({}));
    let points =
        read_aux_field::<Value>(GATEWAY_HISTORY_STORE, "points").unwrap_or_else(|| json!({}));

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
        serde_json::to_value(get_account_data()).unwrap_or_else(|_| json!({})),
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

    let mut out = serde_json::to_string_pretty(&file).unwrap_or_else(|_| "{}".to_string());
    out.push('\n');
    out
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
    Ok(migrate(file))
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

/// 把备份文件里带有的分区写入本机，未包含的分区保持现状。
/// 严格执行先校验全部候选数据、再统一落盘；任一分区校验失败则零副作用返回错误。
pub fn apply_backup(file: &DataFile) -> Result<(), String> {
    let s = &file.sections;

    // 1. 解析并校验全部候选分区（此阶段不对任何 store 做写入）
    let next_accounts: Option<AccountStoreData> =
        if let Some(acc_obj) = s.get("accounts").and_then(|v| v.as_object()) {
            if acc_obj.get("accounts").map(Value::is_array).unwrap_or(false) {
                let current = get_account_data();
                let mut merged = serde_json::to_value(&current)
                    .ok()
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                for (k, v) in acc_obj {
                    merged.insert(k.clone(), v.clone());
                }
                merged.insert("version".to_string(), json!(current.version));
                if !merged.get("groups").map(Value::is_array).unwrap_or(false) {
                    merged.insert("groups".to_string(), json!([]));
                }
                Some(serde_json::from_value(Value::Object(merged)).map_err(|e| e.to_string())?)
            } else {
                None
            }
        } else {
            None
        };

    let next_api_keys: Option<(Vec<KeyEntry>, Vec<AccountGroup>)> =
        if let Some(api_keys_obj) = s.get("apiKeys").and_then(|v| v.as_object()) {
            if let Some(keys_val) = api_keys_obj.get("keys").filter(|v| v.is_array()) {
                let keys: Vec<KeyEntry> =
                    serde_json::from_value(keys_val.clone()).map_err(|e| e.to_string())?;
                let groups: Vec<AccountGroup> = match api_keys_obj
                    .get("groups")
                    .filter(|v| v.is_array())
                {
                    Some(g) => serde_json::from_value(g.clone()).map_err(|e| e.to_string())?,
                    None => Vec::new(),
                };
                Some((keys, groups))
            } else {
                None
            }
        } else {
            None
        };

    let next_account_usage_history: Option<Value> = s
        .get("accountUsageHistory")
        .filter(|v| v.is_object())
        .cloned();

    let next_gateway_usage_history: Option<(Value, Value)> = s
        .get("apiKeyUsageHistory")
        .and_then(|v| v.as_object())
        .map(|gw_hist| {
            let totals = gw_hist
                .get("totals")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}));
            let points = gw_hist
                .get("points")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}));
            (totals, points)
        });

    let mut next_proxy_keys: Option<Vec<ProxyApiKey>> = None;
    let mut next_default_key_patch: Option<Value> = None;
    if let Some(proxy_obj) = s.get("proxyApiKeys").and_then(|v| v.as_object()) {
        if let Some(keys_val) = proxy_obj.get("keys").filter(|v| v.is_array()) {
            next_proxy_keys =
                Some(serde_json::from_value(keys_val.clone()).map_err(|e| e.to_string())?);
        }
        next_default_key_patch = match proxy_obj.get("defaultKey") {
            Some(Value::Null) => Some(json!({
                "apiKey": "",
                "defaultKeyName": "",
                "defaultKeyCreditLimit": 0.0,
            })),
            Some(Value::Object(def_obj)) => {
                let key_str = match def_obj.get("key") {
                    None | Some(Value::Null) => "",
                    Some(Value::String(k)) => k.trim(),
                    Some(_) => {
                        return Err("proxyApiKeys.defaultKey.key 必须是字符串".to_string());
                    }
                };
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
                            let limit = limit_val.as_f64().ok_or_else(|| {
                                "proxyApiKeys.defaultKey.creditLimit 必须是数字".to_string()
                            })?;
                            patch.insert("defaultKeyCreditLimit".to_string(), json!(limit));
                        }
                    }
                    Some(Value::Object(patch))
                }
            }
            Some(_) => return Err("proxyApiKeys.defaultKey 格式无效".to_string()),
            None => None,
        };
    }

    // 2. 所有分区校验通过，统一提交
    if let Some(accounts) = next_accounts {
        set_account_data(accounts);
    }
    if let Some((keys, groups)) = next_api_keys {
        let mut current = get_key_data();
        current.keys = keys;
        current.groups = Some(groups);
        set_key_data(current);
    }
    if let Some(hist) = next_account_usage_history {
        set_aux_field(USAGE_HISTORY_STORE, "history", &hist);
    }
    if let Some((totals, points)) = next_gateway_usage_history {
        set_aux_field(GATEWAY_HISTORY_STORE, "totals", &totals);
        set_aux_field(GATEWAY_HISTORY_STORE, "points", &points);
    }
    if let Some(keys) = next_proxy_keys {
        set_proxy_api_keys(keys);
    }
    if let Some(patch) = next_default_key_patch {
        save_proxy_config(patch);
    }

    flush_store_result().map_err(|e| format!("保存主库失败：{e}"))?;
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
