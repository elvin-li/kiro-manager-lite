use super::codex::toml_string;
use super::{
    app_running, client_efforts, default_effort_of, eol_of, home_dir, kiro_label,
    model_input_tokens, model_output_tokens, model_takes_images, ordered_models, read_json_object,
    restart_mac_app, write_json_file, AppRef, ClientApplyInfo,
};
use crate::store::ProxyClientBackupFile;
use crate::types::KiroModelInfo;
use crate::utils::{read_text_if_exists, write_file_atomic};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::LazyLock;

// ============ WorkBuddy（腾讯） ============

const WORKBUDDY_VENDOR: &str = "Kiro Manager Lite";
const WORKBUDDY_APP_NAME: &str = "WorkBuddy.app";
const WORKBUDDY_BUNDLE_ID: &str = "com.tencent.workbuddy.mac";

pub(crate) fn workbuddy_models_path() -> PathBuf {
    std::env::var("WORKBUDDY_CONFIG_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".workbuddy"))
        .join("models.json")
}

pub(crate) fn workbuddy_files() -> Vec<String> {
    vec![workbuddy_models_path().to_string_lossy().into_owned()]
}

enum WorkbuddyShape {
    Array,
    Object,
}

struct WorkbuddyDoc {
    shape: WorkbuddyShape,
    root: Map<String, Value>,
    models: Vec<Map<String, Value>>,
}

async fn read_workbuddy_doc() -> Result<WorkbuddyDoc, String> {
    let file = workbuddy_models_path();
    let text = read_text_if_exists(&file)
        .await
        .map_err(|e| e.to_string())?;
    let Some(raw) = text.filter(|s| !s.trim().is_empty()) else {
        return Ok(WorkbuddyDoc {
            shape: WorkbuddyShape::Object,
            root: Map::new(),
            models: Vec::new(),
        });
    };
    let parsed: Value = serde_json::from_str(&raw).map_err(|_| {
        format!(
            "{} 不是标准 JSON，为了不覆盖你的自定义模型已停止写入，请先检查这个文件",
            file.display()
        )
    })?;
    match parsed {
        Value::Array(arr) => Ok(WorkbuddyDoc {
            shape: WorkbuddyShape::Array,
            root: Map::new(),
            models: arr.into_iter().filter_map(|v| v.as_object().cloned()).collect(),
        }),
        Value::Object(root) => {
            let models = root
                .get("models")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_object().cloned())
                        .collect()
                })
                .unwrap_or_default();
            Ok(WorkbuddyDoc {
                shape: WorkbuddyShape::Object,
                root,
                models,
            })
        }
        _ => Err(format!(
            "{} 的格式不认识（应为数组或 {{ models: [...] }}）",
            file.display()
        )),
    }
}

async fn write_workbuddy_doc(doc: WorkbuddyDoc) -> Result<(), String> {
    let model_vals: Vec<Value> = doc.models.into_iter().map(Value::Object).collect();
    let content = match doc.shape {
        WorkbuddyShape::Array => Value::Array(model_vals),
        WorkbuddyShape::Object => {
            let mut root = doc.root;
            root.insert("models".to_string(), Value::Array(model_vals));
            Value::Object(root)
        }
    };
    write_json_file(&workbuddy_models_path(), &content, "  ", false).await
}

fn is_workbuddy_ours(m: &Map<String, Value>) -> bool {
    m.get("vendor").and_then(|v| v.as_str()) == Some(WORKBUDDY_VENDOR)
}

fn workbuddy_models(info: &ClientApplyInfo) -> Vec<Map<String, Value>> {
    ordered_models(info)
        .iter()
        .map(|m| {
            let efforts: Vec<String> = m
                .effort
                .as_ref()
                .map(|e| e.options.clone())
                .unwrap_or_default();
            let mut obj = Map::new();
            obj.insert("id".to_string(), Value::String(m.model_id.clone()));
            obj.insert("name".to_string(), Value::String(kiro_label(m)));
            obj.insert(
                "vendor".to_string(),
                Value::String(WORKBUDDY_VENDOR.to_string()),
            );
            obj.insert(
                "url".to_string(),
                Value::String(format!("{}/v1/chat/completions", info.base_url)),
            );
            obj.insert("apiKey".to_string(), Value::String(info.api_key.clone()));
            obj.insert(
                "maxInputTokens".to_string(),
                json!(model_input_tokens(m)),
            );
            obj.insert(
                "maxOutputTokens".to_string(),
                json!(model_output_tokens(m)),
            );
            obj.insert("supportsToolCall".to_string(), Value::Bool(true));
            obj.insert(
                "supportsImages".to_string(),
                Value::Bool(model_takes_images(m)),
            );
            obj.insert(
                "supportsReasoning".to_string(),
                Value::Bool(!efforts.is_empty()),
            );
            if !efforts.is_empty() {
                obj.insert("onlyReasoning".to_string(), Value::Bool(false));
                obj.insert(
                    "reasoning".to_string(),
                    json!({
                        "defaultEffort": default_effort_of(m, &efforts),
                        "supportedEfforts": efforts,
                        "canDisableThinking": true
                    }),
                );
            }
            obj
        })
        .collect()
}

pub(crate) async fn apply_workbuddy(info: &ClientApplyInfo) -> Result<(), String> {
    let mut doc = read_workbuddy_doc().await?;
    let ours = workbuddy_models(info);
    let mut ours_ids: Vec<String> = Vec::new();
    for m in &ours {
        if let Some(id) = m.get("id").and_then(|v| v.as_str()) {
            if !ours_ids.iter().any(|x| x.as_str() == id) {
                ours_ids.push(id.to_string());
            }
        }
    }

    let mut next_models: Vec<Map<String, Value>> = doc
        .models
        .into_iter()
        .filter(|m| !is_workbuddy_ours(m))
        .collect();
    next_models.extend(ours);
    doc.models = next_models;

    if matches!(doc.shape, WorkbuddyShape::Object) {
        if let Some(avail) = doc
            .root
            .get("availableModels")
            .and_then(|v| v.as_array())
            .cloned()
        {
            let mut list: Vec<String> = avail
                .into_iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            for id in ours_ids {
                if !list.iter().any(|existing| existing == &id) {
                    list.push(id);
                }
            }
            doc.root
                .insert("availableModels".to_string(), json!(list));
        }
    }

    write_workbuddy_doc(doc).await
}

pub(crate) async fn restore_workbuddy(backup: &ProxyClientBackupFile) -> Result<(), String> {
    let Ok(mut doc) = read_workbuddy_doc().await else {
        return Ok(());
    };
    let ours_ids: HashSet<String> = doc
        .models
        .iter()
        .filter(|m| is_workbuddy_ours(m))
        .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    doc.models.retain(|m| !is_workbuddy_ours(m));

    if matches!(doc.shape, WorkbuddyShape::Object) {
        if let Some(avail) = doc
            .root
            .get("availableModels")
            .and_then(|v| v.as_array())
            .cloned()
        {
            let before: HashSet<String> = serde_json::from_str::<Value>(&backup.content)
                .ok()
                .and_then(|v| v.get("availableModels").and_then(|a| a.as_array()).cloned())
                .map(|arr| {
                    arr.into_iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();

            let filtered: Vec<Value> = avail
                .into_iter()
                .filter(|id_val| {
                    let s = match id_val {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    !ours_ids.contains(&s) || before.contains(&s)
                })
                .collect();
            doc.root
                .insert("availableModels".to_string(), Value::Array(filtered));
        }
    }

    let untouched = doc.models.is_empty() && doc.root.keys().all(|k| k == "models");
    if untouched && backup.content.trim().is_empty() {
        let path = workbuddy_models_path();
        if backup.existed {
            write_file_atomic(&path, backup.content.as_bytes(), None)
                .await
                .map_err(|e| e.to_string())?;
        } else {
            let _ = tokio::fs::remove_file(&path).await;
        }
        return Ok(());
    }

    write_workbuddy_doc(doc).await
}

pub(crate) async fn workbuddy_applied(info: &ClientApplyInfo) -> bool {
    let Ok(doc) = read_workbuddy_doc().await else {
        return false;
    };
    let ours: Vec<&Map<String, Value>> = doc
        .models
        .iter()
        .filter(|m| is_workbuddy_ours(m))
        .collect();
    if ours.is_empty() {
        return false;
    }
    let urls_ok = ours.iter().all(|m| {
        m.get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .starts_with(&info.base_url)
    });
    let key_ok = ours.iter().any(|m| {
        let key = m.get("apiKey").and_then(|v| v.as_str()).unwrap_or("");
        key == info.api_key || key.starts_with("WBEV1")
    });
    urls_ok && key_ok
}

pub(crate) async fn workbuddy_running() -> bool {
    let pattern = format!("{WORKBUDDY_APP_NAME}/Contents/MacOS/");
    app_running("workbuddy", &["-f", &pattern]).await
}

pub(crate) async fn open_workbuddy() -> Result<(), String> {
    let pattern = format!("{WORKBUDDY_APP_NAME}/Contents/MacOS/");
    restart_mac_app(
        "WorkBuddy",
        "workbuddy",
        AppRef::Id(WORKBUDDY_BUNDLE_ID),
        &["-f", &pattern],
        None,
        None,
        None,
    )
    .await
}

// ============ Qoder CN（阿里） ============

const QODER_PROVIDER_ID: &str = "qoder-custom-6b1d6f3e-4a7c-4e2b-9f1a-4b6c5a0d1e2f";
const QODER_BUNDLE_ID: &str = "com.qodercn.app";

pub(crate) fn qoder_settings_path() -> PathBuf {
    home_dir().join(".qoder-cn").join("settings.json")
}

pub(crate) fn qoder_files() -> Vec<String> {
    vec![qoder_settings_path().to_string_lossy().into_owned()]
}

fn qoder_models(info: &ClientApplyInfo) -> Vec<Value> {
    ordered_models(info)
        .iter()
        .map(|m| {
            let efforts = client_efforts(m);
            let thinking = if !efforts.is_empty() {
                json!({
                    "modes": ["adaptive", "enabled"],
                    "preferredMode": "adaptive",
                    "requiresBudgetForEnabled": false,
                    "supportsEffort": true,
                    "supportedEffortLevels": efforts
                })
            } else {
                json!({
                    "modes": [],
                    "supportsEffort": false,
                    "supportedEffortLevels": []
                })
            };
            json!({
                "model": m.model_id,
                "displayName": kiro_label(m),
                "contextWindow": model_input_tokens(m),
                "maxOutputTokens": model_output_tokens(m),
                "capabilities": {
                    "vision": model_takes_images(m),
                    "thinking": thinking
                }
            })
        })
        .collect()
}

pub(crate) async fn apply_qoder(info: &ClientApplyInfo) -> Result<(), String> {
    let file = qoder_settings_path();
    let mut settings = read_json_object(&file).await?;
    let mut providers = settings
        .get("providers")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();

    providers.insert(
        QODER_PROVIDER_ID.to_string(),
        json!({
            "baseUrl": info.base_url,
            "apiKey": info.api_key,
            "type": "openai-compatible",
            "protocol": "anthropic",
            "authType": "api-key",
            "model": info.model,
            "models": qoder_models(info)
        }),
    );
    settings.insert("providers".to_string(), Value::Object(providers));
    write_json_file(&file, &Value::Object(settings), "  ", true).await
}

pub(crate) async fn restore_qoder() -> Result<(), String> {
    let file = qoder_settings_path();
    let Ok(mut settings) = read_json_object(&file).await else {
        return Ok(());
    };
    let Some(mut providers) = settings
        .get("providers")
        .and_then(|v| v.as_object())
        .cloned()
    else {
        return Ok(());
    };
    if !providers.contains_key(QODER_PROVIDER_ID) {
        return Ok(());
    }
    providers.remove(QODER_PROVIDER_ID);
    if providers.is_empty() {
        settings.remove("providers");
    } else {
        settings.insert("providers".to_string(), Value::Object(providers));
    }
    write_json_file(&file, &Value::Object(settings), "  ", true).await
}

pub(crate) async fn qoder_applied(info: &ClientApplyInfo) -> bool {
    let Ok(settings) = read_json_object(&qoder_settings_path()).await else {
        return false;
    };
    let Some(ours) = settings
        .get("providers")
        .and_then(|p| p.get(QODER_PROVIDER_ID))
        .and_then(|v| v.as_object())
    else {
        return false;
    };
    ours.get("baseUrl").and_then(|v| v.as_str()) == Some(info.base_url.as_str())
        && ours.get("apiKey").and_then(|v| v.as_str()) == Some(info.api_key.as_str())
}

pub(crate) async fn qoder_running() -> bool {
    app_running("qoder", &["-f", "Qoder CN.app/Contents/MacOS/"]).await
}

pub(crate) async fn open_qoder() -> Result<(), String> {
    restart_mac_app(
        "Qoder CN",
        "qoder",
        AppRef::Id(QODER_BUNDLE_ID),
        &["-f", "Qoder CN.app/Contents/MacOS/"],
        None,
        None,
        None,
    )
    .await
}

// ============ ZCode（智谱） ============

const ZCODE_PROVIDER_ID: &str = "kiro-manager-lite";
const ZCODE_BUNDLE_ID: &str = "dev.zcode.app";

pub(crate) fn zcode_config_path() -> PathBuf {
    let root = ["ZCODE_DESKTOP_HOME_DIR", "HOME", "USERPROFILE"]
        .into_iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(home_dir);
    root.join(".zcode").join("v2").join("provider_config.json")
}

pub(crate) fn zcode_files() -> Vec<String> {
    vec![zcode_config_path().to_string_lossy().into_owned()]
}

fn ensure_object_field<'a>(map: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let is_obj = map.get(key).map(|v| v.is_object()).unwrap_or(false);
    if !is_obj {
        map.insert(key.to_string(), Value::Object(Map::new()));
    }
    map.get_mut(key).and_then(|v| v.as_object_mut()).unwrap()
}

fn ensure_array_field<'a>(map: &'a mut Map<String, Value>, key: &str) -> &'a mut Vec<Value> {
    let is_arr = map.get(key).map(|v| v.is_array()).unwrap_or(false);
    if !is_arr {
        map.insert(key.to_string(), Value::Array(Vec::new()));
    }
    map.get_mut(key).and_then(|v| v.as_array_mut()).unwrap()
}

fn ensure_zcode_structure(doc: &mut Map<String, Value>) {
    if !doc.contains_key("schemaVersion") || doc.get("schemaVersion") == Some(&Value::Null) {
        doc.insert("schemaVersion".to_string(), json!(1));
    }
    let config = ensure_object_field(doc, "config");
    ensure_array_field(config, "providerOrder");
    {
        let pr = ensure_object_field(config, "providerConfigRules");
        ensure_array_field(pr, "providerRules");
    }
    {
        let mr = ensure_object_field(config, "modelConfigRules");
        ensure_array_field(mr, "providerModelRules");
        ensure_array_field(mr, "manualProviderModelRules");
    }
}

fn drop_zcode_entries(doc: &mut Map<String, Value>) -> bool {
    ensure_zcode_structure(doc);
    let config = doc.get_mut("config").and_then(|v| v.as_object_mut()).unwrap();

    let order_before = config
        .get("providerOrder")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let providers_before = config
        .get("providerConfigRules")
        .and_then(|v| v.get("providerRules"))
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let manual_before = config
        .get("modelConfigRules")
        .and_then(|v| v.get("manualProviderModelRules"))
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let before = order_before + providers_before + manual_before;

    if let Some(arr) = config
        .get_mut("providerOrder")
        .and_then(|v| v.as_array_mut())
    {
        arr.retain(|id| id.as_str() != Some(ZCODE_PROVIDER_ID));
    }
    if let Some(arr) = config
        .get_mut("providerConfigRules")
        .and_then(|v| v.get_mut("providerRules"))
        .and_then(|v| v.as_array_mut())
    {
        arr.retain(|r| r.get("providerId").and_then(|v| v.as_str()) != Some(ZCODE_PROVIDER_ID));
    }
    if let Some(mr) = config
        .get_mut("modelConfigRules")
        .and_then(|v| v.as_object_mut())
    {
        if let Some(arr) = mr
            .get_mut("manualProviderModelRules")
            .and_then(|v| v.as_array_mut())
        {
            arr.retain(|r| {
                r.get("providerId").and_then(|v| v.as_str()) != Some(ZCODE_PROVIDER_ID)
            });
        }
        if let Some(arr) = mr
            .get_mut("providerModelRules")
            .and_then(|v| v.as_array_mut())
        {
            arr.retain(|r| {
                r.get("providerId").and_then(|v| v.as_str()) != Some(ZCODE_PROVIDER_ID)
            });
        }
    }

    let order_after = config
        .get("providerOrder")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let providers_after = config
        .get("providerConfigRules")
        .and_then(|v| v.get("providerRules"))
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let manual_after = config
        .get("modelConfigRules")
        .and_then(|v| v.get("manualProviderModelRules"))
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let after = order_after + providers_after + manual_after;

    after != before
}

fn zcode_model_rule(m: &KiroModelInfo) -> Value {
    let efforts = client_efforts(m);
    let reasoning_level = if !efforts.is_empty() {
        json!({
            "values": efforts,
            "map": r#"{"thinking": {"type": "adaptive"}, "output_config": {"effort": reasoningLevel}}"#
        })
    } else {
        json!({
            "values": ["disabled"],
            "map": "{}"
        })
    };
    json!({
        "providerId": ZCODE_PROVIDER_ID,
        "modelId": m.model_id,
        "config": {
            "enabled": true,
            "properties": {
                "contextWindow": model_input_tokens(m),
                "supportsJsonSchemaOutput": false,
                "supportsNativeWebSearch": false,
                "supportsMidConversationSystem": false,
                "inputFormat": {
                    "supportsImage": model_takes_images(m),
                    "supportsVideo": false,
                    "supportsPdf": false
                }
            },
            "optionSpecs": {
                "reasoningLevel": reasoning_level,
                "maxOutputTokens": { "max": model_output_tokens(m) }
            }
        }
    })
}

pub(crate) async fn apply_zcode(info: &ClientApplyInfo) -> Result<(), String> {
    let file = zcode_config_path();
    let mut doc = read_json_object(&file).await?;
    drop_zcode_entries(&mut doc);
    let models = ordered_models(info);
    let model_ids: Vec<String> = models.iter().map(|m| m.model_id.clone()).collect();
    let manual_rules: Vec<Value> = models.iter().map(zcode_model_rule).collect();

    let config = doc.get_mut("config").and_then(|v| v.as_object_mut()).unwrap();
    config
        .get_mut("providerOrder")
        .and_then(|v| v.as_array_mut())
        .unwrap()
        .push(Value::String(ZCODE_PROVIDER_ID.to_string()));
    config
        .get_mut("providerConfigRules")
        .and_then(|v| v.get_mut("providerRules"))
        .and_then(|v| v.as_array_mut())
        .unwrap()
        .push(json!({
            "providerId": ZCODE_PROVIDER_ID,
            "providerName": "Kiro Manager Lite",
            "config": {
                "group": "standard-personal",
                "access": { "type": "api-key", "apiKey": info.api_key },
                "api": { "type": "anthropic-messages", "baseUrl": info.base_url },
                "personalModelIds": model_ids,
                "modelOrder": model_ids
            }
        }));
    config
        .get_mut("modelConfigRules")
        .and_then(|v| v.get_mut("manualProviderModelRules"))
        .and_then(|v| v.as_array_mut())
        .unwrap()
        .extend(manual_rules);

    write_json_file(&file, &Value::Object(doc), "  ", true).await
}

pub(crate) async fn restore_zcode() -> Result<(), String> {
    let file = zcode_config_path();
    let Ok(mut doc) = read_json_object(&file).await else {
        return Ok(());
    };
    if !drop_zcode_entries(&mut doc) {
        return Ok(());
    }
    write_json_file(&file, &Value::Object(doc), "  ", true).await
}

pub(crate) async fn zcode_applied(info: &ClientApplyInfo) -> bool {
    let Ok(mut doc) = read_json_object(&zcode_config_path()).await else {
        return false;
    };
    ensure_zcode_structure(&mut doc);
    let Some(providers) = doc
        .get("config")
        .and_then(|c| c.get("providerConfigRules"))
        .and_then(|p| p.get("providerRules"))
        .and_then(|r| r.as_array())
    else {
        return false;
    };
    let Some(ours) = providers
        .iter()
        .find(|r| r.get("providerId").and_then(|v| v.as_str()) == Some(ZCODE_PROVIDER_ID))
    else {
        return false;
    };
    let Some(cfg) = ours.get("config") else {
        return false;
    };
    cfg.get("api")
        .and_then(|a| a.get("baseUrl"))
        .and_then(|v| v.as_str())
        == Some(info.base_url.as_str())
        && cfg
            .get("access")
            .and_then(|a| a.get("apiKey"))
            .and_then(|v| v.as_str())
            == Some(info.api_key.as_str())
}

pub(crate) async fn zcode_running() -> bool {
    app_running("zcode", &["-f", "ZCode.app/Contents/MacOS/ZCode"]).await
}

pub(crate) async fn open_zcode() -> Result<(), String> {
    restart_mac_app(
        "ZCode",
        "zcode",
        AppRef::Id(ZCODE_BUNDLE_ID),
        &["-f", "ZCode.app/Contents/MacOS/ZCode"],
        None,
        None,
        None,
    )
    .await
}

// ============ Kimi Code（月之暗面） ============

const KIMI_PROVIDER_ID: &str = "kiro-manager-lite";
const KIMI_BUNDLE_ID: &str = "com.kimi.code.desktop";
const KIMI_SEARCH_HEADER: &str = "[services.moonshot_search]";

pub(crate) fn kimi_config_path() -> PathBuf {
    std::env::var("KIMI_CODE_HOME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".kimi-code"))
        .join("config.toml")
}

pub(crate) fn kimi_files() -> Vec<String> {
    vec![kimi_config_path().to_string_lossy().into_owned()]
}

fn is_kimi_search_header(header: &str) -> bool {
    header == KIMI_SEARCH_HEADER || header.starts_with("[services.moonshot_search.")
}

fn is_kimi_our_header(line: &str) -> bool {
    let header = line.trim();
    header.starts_with(&format!(r#"[providers."{KIMI_PROVIDER_ID}"]"#))
        || header.starts_with(&format!(r#"[providers."{KIMI_PROVIDER_ID}"."#))
        || header.starts_with(&format!(r#"[models."{KIMI_PROVIDER_ID}/"#))
        || is_kimi_search_header(header)
}

fn kimi_search_section(content: &str) -> String {
    let mut out = Vec::new();
    let mut inside = false;
    for line in content.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        if line.trim_start().starts_with('[') {
            inside = is_kimi_search_header(line.trim());
        }
        if inside {
            out.push(line);
        }
    }
    out.join("\n").trim_end().to_string()
}

fn drop_kimi_sections(content: &str) -> String {
    let newline = eol_of(content);
    let mut out = Vec::new();
    let mut skipping = false;
    if !content.is_empty() {
        for line in content.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
            if line.trim_start().starts_with('[') {
                skipping = is_kimi_our_header(line);
            }
            if !skipping {
                out.push(line);
            }
        }
    }
    out.join(newline).trim_end().to_string()
}

fn toml_string_array(values: &[String]) -> String {
    let items: Vec<String> = values
        .iter()
        .map(|v| format!(r#""{}""#, toml_string(v)))
        .collect();
    format!("[ {} ]", items.join(", "))
}

fn kimi_sections(info: &ClientApplyInfo) -> String {
    let mut lines = vec![
        format!(r#"[providers."{KIMI_PROVIDER_ID}"]"#),
        r#"type = "anthropic""#.to_string(),
        format!(r#"base_url = "{}""#, toml_string(&info.base_url)),
        format!(r#"api_key = "{}""#, toml_string(&info.api_key)),
        String::new(),
        KIMI_SEARCH_HEADER.to_string(),
        format!(
            r#"base_url = "{}/kimi/search""#,
            toml_string(&info.base_url)
        ),
        format!(r#"api_key = "{}""#, toml_string(&info.api_key)),
    ];

    for m in ordered_models(info) {
        let efforts = client_efforts(&m);
        let mut capabilities = Vec::new();
        if !efforts.is_empty() {
            capabilities.push("thinking".to_string());
        }
        if model_takes_images(&m) {
            capabilities.push("image_in".to_string());
        }
        capabilities.push("tool_use".to_string());

        lines.push(String::new());
        lines.push(format!(
            r#"[models."{KIMI_PROVIDER_ID}/{}"]"#,
            toml_string(&m.model_id)
        ));
        lines.push(format!(r#"provider = "{KIMI_PROVIDER_ID}""#));
        lines.push(format!(r#"model = "{}""#, toml_string(&m.model_id)));
        lines.push(format!(
            r#"display_name = "{}""#,
            toml_string(&kiro_label(&m))
        ));
        lines.push(format!("max_context_size = {}", model_input_tokens(&m)));
        lines.push(format!("max_output_size = {}", model_output_tokens(&m)));
        lines.push(format!("capabilities = {}", toml_string_array(&capabilities)));

        if !efforts.is_empty() {
            let def_eff = default_effort_of(&m, &efforts);
            lines.push(format!("support_efforts = {}", toml_string_array(&efforts)));
            lines.push(format!(r#"default_effort = "{def_eff}""#));
            lines.push("adaptive_thinking = true".to_string());
        }
    }

    lines.join("\n")
}

pub(crate) async fn apply_kimi(info: &ClientApplyInfo) -> Result<(), String> {
    let file = kimi_config_path();
    let existing = read_text_if_exists(&file)
        .await
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let kept = drop_kimi_sections(&existing);
    let prefix = if kept.is_empty() {
        String::new()
    } else {
        format!("{kept}\n\n")
    };
    let content = format!("{prefix}{}\n", kimi_sections(info));
    write_file_atomic(&file, content.as_bytes(), Some(0o600))
        .await
        .map_err(|e| e.to_string())
}

pub(crate) async fn restore_kimi(original: Option<&str>) -> Result<(), String> {
    let file = kimi_config_path();
    let Some(content) = read_text_if_exists(&file).await.map_err(|e| e.to_string())? else {
        return Ok(());
    };
    let kept = drop_kimi_sections(&content);
    let saved = original.map(kimi_search_section).unwrap_or_default();
    let user_search = if saved.contains("/kimi/search") {
        String::new()
    } else {
        saved
    };
    let parts: Vec<&str> = [kept.as_str(), user_search.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
    let next = parts.join("\n\n");
    if next == content.trim_end() {
        return Ok(());
    }
    let payload = if next.is_empty() {
        String::new()
    } else {
        format!("{next}\n")
    };
    write_file_atomic(&file, payload.as_bytes(), None)
        .await
        .map_err(|e| e.to_string())
}

pub(crate) async fn kimi_applied(info: &ClientApplyInfo) -> bool {
    let content = read_text_if_exists(&kimi_config_path())
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let target_header = format!(r#"[providers."{KIMI_PROVIDER_ID}"]"#);
    let lines: Vec<&str> = content
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let Some(start) = lines.iter().position(|l| l.trim() == target_header) else {
        return false;
    };
    let mut body = Vec::new();
    for line in &lines[start + 1..] {
        if line.trim_start().starts_with('[') {
            break;
        }
        body.push(*line);
    }

    static BASE_URL_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"^\s*base_url\s*=\s*["']([^"']*)["']"#).unwrap());
    static API_KEY_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"^\s*api_key\s*=\s*["']([^"']*)["']"#).unwrap());

    let base_url = body
        .iter()
        .find_map(|l| BASE_URL_RE.captures(l).and_then(|c| c.get(1)).map(|m| m.as_str()));
    let api_key = body
        .iter()
        .find_map(|l| API_KEY_RE.captures(l).and_then(|c| c.get(1)).map(|m| m.as_str()));

    base_url == Some(info.base_url.as_str()) && api_key == Some(info.api_key.as_str())
}

pub(crate) async fn kimi_running() -> bool {
    app_running("kimi", &["-f", "Kimi Code.app/Contents/MacOS/Kimi Code"]).await
}

pub(crate) async fn open_kimi() -> Result<(), String> {
    restart_mac_app(
        "Kimi Code",
        "kimi",
        AppRef::Id(KIMI_BUNDLE_ID),
        &["-f", "Kimi Code.app/Contents/MacOS/Kimi Code"],
        None,
        None,
        None,
    )
    .await
}
