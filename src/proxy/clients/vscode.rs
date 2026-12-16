use super::{
    app_running, home_dir, kiro_label, model_input_tokens, model_output_tokens, model_takes_images,
    ordered_models, restart_mac_app, write_json_file, AppRef, ClientApplyInfo,
};
use crate::utils::read_text_if_exists;
use serde_json::{json, Map, Value};
use std::path::PathBuf;

const VSCODE_GROUP: &str = "Kiro Manager Lite";
const VSCODE_BUNDLE_ID: &str = "com.microsoft.VSCode";

fn vscode_user_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        return home_dir()
            .join("Library")
            .join("Application Support")
            .join("Code")
            .join("User");
    }
    if cfg!(target_os = "windows") {
        let roaming = std::env::var("APPDATA")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData").join("Roaming"));
        return roaming.join("Code").join("User");
    }
    home_dir().join(".config").join("Code").join("User")
}

pub(crate) fn vscode_models_path() -> PathBuf {
    vscode_user_dir().join("chatLanguageModels.json")
}

pub(crate) fn vscode_files() -> Vec<String> {
    vec![vscode_models_path().to_string_lossy().into_owned()]
}

async fn read_vscode_groups() -> Result<Vec<Map<String, Value>>, String> {
    let file = vscode_models_path();
    let text = read_text_if_exists(&file)
        .await
        .map_err(|e| e.to_string())?;
    let Some(raw) = text.filter(|s| !s.trim().is_empty()) else {
        return Ok(Vec::new());
    };
    let parsed: Value = serde_json::from_str(&raw).map_err(|_| {
        format!(
            "{} 不是标准 JSON（可能手动加了注释或尾逗号），为了不覆盖你的配置已停止写入，请先检查这个文件",
            file.display()
        )
    })?;
    let arr = parsed
        .as_array()
        .ok_or_else(|| format!("{} 应该是一个数组", file.display()))?;
    Ok(arr.iter().filter_map(|v| v.as_object().cloned()).collect())
}

async fn write_vscode_groups(groups: &[Map<String, Value>]) -> Result<(), String> {
    let arr: Vec<Value> = groups.iter().cloned().map(Value::Object).collect();
    write_json_file(&vscode_models_path(), &Value::Array(arr), "\t", false).await
}

fn vscode_models(info: &ClientApplyInfo) -> Vec<Value> {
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
                "url".to_string(),
                Value::String(format!("{}/v1/chat/completions", info.base_url)),
            );
            obj.insert(
                "apiType".to_string(),
                Value::String("chat-completions".to_string()),
            );
            obj.insert("toolCalling".to_string(), Value::Bool(true));
            obj.insert("vision".to_string(), Value::Bool(model_takes_images(m)));
            obj.insert(
                "maxInputTokens".to_string(),
                json!(model_input_tokens(m)),
            );
            obj.insert(
                "maxOutputTokens".to_string(),
                json!(model_output_tokens(m)),
            );
            if !efforts.is_empty() {
                obj.insert("thinking".to_string(), Value::Bool(true));
                obj.insert("supportsReasoningEffort".to_string(), json!(efforts));
                obj.insert(
                    "reasoningEffortFormat".to_string(),
                    Value::String("chat-completions".to_string()),
                );
            }
            obj.insert(
                "requestHeaders".to_string(),
                json!({ "Authorization": format!("Bearer {}", info.api_key) }),
            );
            Value::Object(obj)
        })
        .collect()
}

fn is_our_group(g: &Map<String, Value>) -> bool {
    g.get("name").and_then(|v| v.as_str()) == Some(VSCODE_GROUP)
        && g.get("vendor").and_then(|v| v.as_str()) == Some("customendpoint")
}

pub(crate) async fn apply_vscode(info: &ClientApplyInfo) -> Result<(), String> {
    let mut groups = read_vscode_groups().await?;
    let mut ours = Map::new();
    ours.insert("name".to_string(), Value::String(VSCODE_GROUP.to_string()));
    ours.insert(
        "vendor".to_string(),
        Value::String("customendpoint".to_string()),
    );
    ours.insert(
        "apiType".to_string(),
        Value::String("chat-completions".to_string()),
    );
    ours.insert("models".to_string(), Value::Array(vscode_models(info)));

    if let Some(idx) = groups.iter().position(is_our_group) {
        groups[idx] = ours;
    } else {
        groups.push(ours);
    }
    write_vscode_groups(&groups).await
}

pub(crate) async fn restore_vscode(existed_before: bool) -> Result<(), String> {
    let Ok(groups) = read_vscode_groups().await else {
        return Ok(());
    };
    let rest: Vec<Map<String, Value>> = groups.into_iter().filter(|g| !is_our_group(g)).collect();
    if rest.is_empty() && !existed_before {
        let _ = tokio::fs::remove_file(vscode_models_path()).await;
        return Ok(());
    }
    write_vscode_groups(&rest).await
}

pub(crate) async fn vscode_applied(info: &ClientApplyInfo) -> bool {
    let Ok(groups) = read_vscode_groups().await else {
        return false;
    };
    let Some(ours) = groups.into_iter().find(is_our_group) else {
        return false;
    };
    let Some(models) = ours.get("models").and_then(|v| v.as_array()) else {
        return false;
    };
    if models.is_empty() {
        return false;
    }
    let expected_auth = format!("Bearer {}", info.api_key);
    let all_urls_match = models.iter().all(|m| {
        m.get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .starts_with(&info.base_url)
    });
    let any_key_match = models.iter().any(|m| {
        m.get("requestHeaders")
            .and_then(|h| h.get("Authorization"))
            .and_then(|v| v.as_str())
            == Some(expected_auth.as_str())
    });
    all_urls_match && any_key_match
}

pub(crate) async fn vscode_running() -> bool {
    app_running("vscode", &["-x", "Code"]).await
}

pub(crate) async fn open_vscode() -> Result<(), String> {
    restart_mac_app(
        "VS Code",
        "vscode",
        AppRef::Id(VSCODE_BUNDLE_ID),
        &["-x", "Code"],
        None,
        Some("VS Code 没能自动退出（可能有未保存的文件在等你确认），请手动退出后再打开"),
        None,
    )
    .await
}
