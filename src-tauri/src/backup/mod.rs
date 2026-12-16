pub mod scheduler;

use crate::store::aux::{clear_aux_store, read_aux_field, set_aux_field};
use crate::store::{
    get_account_data, get_backup_dir, get_data_dir, get_key_data, get_proxy_api_keys,
    get_proxy_config, reset_store_data, save_proxy_config, set_account_data, set_key_data,
    set_proxy_api_keys, flush_store, PRE_RUST_STORE_COPY, PRE_UPGRADE_STORE_COPY,
};
use crate::types::{AccountStoreData, DataBackupSummary, ProxyApiKey};
use crate::utils::{local_iso, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tauri::{AppHandle, Manager, Runtime};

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

/// 把备份文件里带有的分区写入本机，未包含的分区保持现状
pub fn apply_backup(file: &DataFile) -> Result<(), String> {
    let s = &file.sections;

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
            let next: AccountStoreData =
                serde_json::from_value(Value::Object(merged)).map_err(|e| e.to_string())?;
            set_account_data(next);
        }
    }

    if let Some(api_keys_obj) = s.get("apiKeys").and_then(|v| v.as_object()) {
        if let Some(keys_val) = api_keys_obj.get("keys").filter(|v| v.is_array()) {
            let mut current = get_key_data();
            current.keys = serde_json::from_value(keys_val.clone()).map_err(|e| e.to_string())?;
            current.groups = match api_keys_obj.get("groups").filter(|v| v.is_array()) {
                Some(g) => Some(serde_json::from_value(g.clone()).map_err(|e| e.to_string())?),
                None => Some(Vec::new()),
            };
            set_key_data(current);
        }
    }

    if let Some(hist) = s.get("accountUsageHistory").filter(|v| v.is_object()) {
        set_aux_field(USAGE_HISTORY_STORE, "history", hist);
    }

    if let Some(gw_hist) = s.get("apiKeyUsageHistory").and_then(|v| v.as_object()) {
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
        set_aux_field(GATEWAY_HISTORY_STORE, "totals", &totals);
        set_aux_field(GATEWAY_HISTORY_STORE, "points", &points);
    }

    if let Some(proxy_obj) = s.get("proxyApiKeys").and_then(|v| v.as_object()) {
        if let Some(keys_val) = proxy_obj.get("keys").filter(|v| v.is_array()) {
            let keys: Vec<ProxyApiKey> =
                serde_json::from_value(keys_val.clone()).map_err(|e| e.to_string())?;
            set_proxy_api_keys(keys);
        }
        if let Some(def_obj) = proxy_obj.get("defaultKey").and_then(|v| v.as_object()) {
            if let Some(key_str) = def_obj
                .get("key")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let mut patch = Map::new();
                patch.insert("apiKey".to_string(), json!(key_str));
                if let Some(name) = def_obj.get("name").and_then(|v| v.as_str()) {
                    patch.insert("defaultKeyName".to_string(), json!(name));
                }
                if let Some(limit) = def_obj.get("creditLimit").and_then(|v| v.as_f64()) {
                    patch.insert("defaultKeyCreditLimit".to_string(), json!(limit));
                }
                save_proxy_config(Value::Object(patch));
            }
        }
    }

    flush_store();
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

/// 清理渲染进程本地存储（localStorage / sessionStorage）
pub async fn clear_renderer_storage<R: Runtime>(app: &AppHandle<R>) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.eval("try { localStorage.clear(); sessionStorage.clear(); } catch (_) {}");
    }
}
