use super::{
    cli_invoke, home_dir, kiro_label, model_input_tokens, open_in_terminal, ordered_models,
    read_json_object, restart_mac_app, write_json_file, AppRef, ClientApplyInfo, CLIENT_EFFORTS,
};
use crate::types::KiroModelInfo;
use crate::utils::read_text_if_exists;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::LazyLock;

const CLAUDE_3P_CONFIG_ID: &str = "00000000-0000-4000-8000-0000000001ff";

// ============ Claude Code ============

/// Claude Code 的配置文件：默认 settings.json；它不存在而老版本的 claude.json 存在时用后者
pub(crate) fn claude_settings_path() -> PathBuf {
    let dir = home_dir().join(".claude");
    let settings = dir.join("settings.json");
    let legacy = dir.join("claude.json");
    if settings.exists() || !legacy.exists() {
        settings
    } else {
        legacy
    }
}

pub(crate) fn claude_code_files() -> Vec<String> {
    vec![claude_settings_path().to_string_lossy().into_owned()]
}

fn pick_family(models: &[KiroModelInfo], family: &str, fallback: &str) -> String {
    let prefix = format!("claude-{family}");
    models
        .iter()
        .find(|m| m.model_id.starts_with(&prefix))
        .map(|m| m.model_id.clone())
        .unwrap_or_else(|| fallback.to_string())
}

fn claude_behaves_as(m: &KiroModelInfo) -> Option<String> {
    let options = m
        .effort
        .as_ref()
        .map(|e| e.options.as_slice())
        .unwrap_or(&[]);
    if options.is_empty() {
        return None;
    }
    if m.model_id.starts_with("claude-") {
        return Some(m.model_id.replace('.', "-"));
    }
    if options.iter().any(|o| o == "xhigh") {
        Some("claude-opus-5".to_string())
    } else {
        Some("claude-opus-4-6".to_string())
    }
}

fn claude_code_id(model_id: &str) -> String {
    if let Some(rest) = model_id.strip_prefix("claude-") {
        format!("kiro-{rest}")
    } else {
        model_id.to_string()
    }
}

fn claude_code_model(m: &KiroModelInfo) -> String {
    let id = claude_code_id(&m.model_id);
    if model_input_tokens(m) >= 1_000_000 {
        format!("{id}[1m]")
    } else {
        id
    }
}

fn claude_capabilities(m: &KiroModelInfo) -> Option<String> {
    let options = m
        .effort
        .as_ref()
        .map(|e| e.options.as_slice())
        .unwrap_or(&[]);
    if options.is_empty() {
        return None;
    }
    let mut caps = vec!["effort"];
    if options.iter().any(|o| o == "xhigh") {
        caps.push("xhigh_effort");
    }
    if options.iter().any(|o| o == "max") {
        caps.push("max_effort");
    }
    caps.extend([
        "thinking",
        "adaptive_thinking",
        "interleaved_thinking",
    ]);
    Some(caps.join(","))
}

pub(crate) async fn apply_claude_code(info: &ClientApplyInfo) -> Result<(), String> {
    let file = claude_settings_path();
    let mut config = read_json_object(&file).await?;
    let mut env = config
        .get("env")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();

    let models: Vec<KiroModelInfo> = if info.models.is_empty() {
        vec![KiroModelInfo {
            model_id: info.model.clone(),
            ..Default::default()
        }]
    } else {
        info.models.clone()
    };
    let by_id = |id: &str| -> KiroModelInfo {
        models
            .iter()
            .find(|m| m.model_id == id)
            .cloned()
            .unwrap_or_else(|| KiroModelInfo {
                model_id: id.to_string(),
                ..Default::default()
            })
    };
    let main_model = by_id(&info.model);

    env.insert(
        "ANTHROPIC_BASE_URL".to_string(),
        Value::String(info.base_url.clone()),
    );
    env.insert(
        "ANTHROPIC_AUTH_TOKEN".to_string(),
        Value::String(info.api_key.clone()),
    );
    env.insert(
        "ANTHROPIC_MODEL".to_string(),
        Value::String(claude_code_model(&main_model)),
    );

    let pins = [
        ("OPUS", by_id(&pick_family(&models, "opus", &info.model))),
        ("SONNET", by_id(&pick_family(&models, "sonnet", &info.model))),
        ("HAIKU", by_id(&pick_family(&models, "haiku", "claude-haiku-4.5"))),
    ];
    for (family, m) in pins {
        let key = format!("ANTHROPIC_DEFAULT_{family}_MODEL");
        env.insert(key.clone(), Value::String(claude_code_model(&m)));
        env.insert(format!("{key}_NAME"), Value::String(kiro_label(&m)));
        let cap_key = format!("{key}_SUPPORTED_CAPABILITIES");
        if let Some(caps) = claude_capabilities(&m) {
            env.insert(cap_key, Value::String(caps));
        } else {
            env.remove(&cap_key);
        }
    }
    config.insert("env".to_string(), Value::Object(env));

    let options: Vec<Value> = models
        .iter()
        .map(|m| {
            let mut obj = Map::new();
            obj.insert("model".to_string(), Value::String(claude_code_model(m)));
            obj.insert("label".to_string(), Value::String(kiro_label(m)));
            let rate = m
                .rate
                .map(|r| format!(" · {r}x 积分"))
                .unwrap_or_default();
            let desc = if m.model_id == "auto" {
                "由 Kiro 按任务自动选择模型".to_string()
            } else {
                format!("经 Kiro 本地反代{rate}")
            };
            obj.insert("description".to_string(), Value::String(desc));
            if let Some(behaves) = claude_behaves_as(m) {
                obj.insert("behavesAs".to_string(), Value::String(behaves));
            }
            Value::Object(obj)
        })
        .collect();

    config.insert(
        "modelPicker".to_string(),
        json!({
            "replaceBuiltInOptions": true,
            "options": options
        }),
    );

    write_json_file(&file, &Value::Object(config), "  ", false).await
}

pub(crate) async fn claude_code_applied(info: &ClientApplyInfo) -> bool {
    let Ok(config) = read_json_object(&claude_settings_path()).await else {
        return false;
    };
    config
        .get("env")
        .and_then(|v| v.as_object())
        .and_then(|env| env.get("ANTHROPIC_BASE_URL"))
        .and_then(|v| v.as_str())
        == Some(info.base_url.as_str())
}

pub(crate) fn claude_code_command() -> String {
    cli_invoke("claudeCode", "claude")
}

pub(crate) async fn open_claude_code() -> Result<(), String> {
    open_in_terminal(&claude_code_command()).await
}

// ============ Claude 桌面版（3P 模式） ============

fn claude_3p_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        home_dir()
            .join("Library")
            .join("Application Support")
            .join("Claude-3p")
    } else if cfg!(target_os = "windows") {
        let local = std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData").join("Local"));
        local.join("Claude-3p")
    } else {
        home_dir().join(".config").join("Claude-3p")
    }
}

fn claude_3p_mode_path() -> PathBuf {
    claude_3p_dir().join("claude_desktop_config.json")
}

fn claude_3p_config_path() -> PathBuf {
    claude_3p_dir()
        .join("configLibrary")
        .join(format!("{CLAUDE_3P_CONFIG_ID}.json"))
}

fn claude_3p_meta_path() -> PathBuf {
    claude_3p_dir().join("configLibrary").join("_meta.json")
}

pub(crate) fn claude_app_files() -> Vec<String> {
    vec![
        claude_3p_mode_path().to_string_lossy().into_owned(),
        claude_3p_config_path().to_string_lossy().into_owned(),
        claude_3p_meta_path().to_string_lossy().into_owned(),
    ]
}

pub(crate) fn claude_app_display_files() -> Vec<String> {
    vec![claude_3p_config_path().to_string_lossy().into_owned()]
}

fn claude_max_effort(options: &[String]) -> Option<&'static str> {
    options
        .iter()
        .filter_map(|opt| CLIENT_EFFORTS.iter().position(|e| *e == opt))
        .max()
        .map(|idx| CLIENT_EFFORTS[idx])
}

fn claude_app_model_name(model_id: &str) -> String {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(claude-[a-z]+-\d+)\.(\d{1,2})($|[^\d])").unwrap());
    RE.replace(model_id, "${1}-${2}${3}").into_owned()
}

pub(crate) async fn apply_claude_app(info: &ClientApplyInfo) -> Result<(), String> {
    // 1. 打开 3P 模式
    let mode_path = claude_3p_mode_path();
    let mut mode = read_json_object(&mode_path).await.unwrap_or_default();
    mode.insert(
        "deploymentMode".to_string(),
        Value::String("3p".to_string()),
    );
    write_json_file(&mode_path, &Value::Object(mode), "  ", false).await?;

    // 2. 网关配置
    let ordered = ordered_models(info);
    let mut models: Vec<Value> = ordered
        .iter()
        .enumerate()
        .map(|(index, m)| {
            let supports_1m = model_input_tokens(m) >= 1_000_000;
            let cap = m
                .effort
                .as_ref()
                .and_then(|e| claude_max_effort(&e.options));
            let mut obj = Map::new();
            obj.insert(
                "name".to_string(),
                Value::String(claude_app_model_name(&m.model_id)),
            );
            obj.insert("labelOverride".to_string(), Value::String(kiro_label(m)));
            if supports_1m {
                obj.insert("supports1m".to_string(), Value::Bool(true));
                if index == 0 {
                    obj.insert("prefer1m".to_string(), Value::Bool(true));
                }
            }
            if let Some(c) = cap {
                obj.insert("maxEffort".to_string(), Value::String(c.to_string()));
            }
            Value::Object(obj)
        })
        .collect();

    if models.is_empty() {
        models.push(json!({ "name": claude_app_model_name(&info.model) }));
    }

    let mut cfg = Map::new();
    cfg.insert(
        "inferenceProvider".to_string(),
        Value::String("gateway".to_string()),
    );
    cfg.insert(
        "inferenceCredentialKind".to_string(),
        Value::String("static".to_string()),
    );
    cfg.insert(
        "inferenceGatewayBaseUrl".to_string(),
        Value::String(info.base_url.clone()),
    );
    cfg.insert(
        "inferenceGatewayApiKey".to_string(),
        Value::String(info.api_key.clone()),
    );
    cfg.insert(
        "inferenceGatewayAuthScheme".to_string(),
        Value::String("bearer".to_string()),
    );
    cfg.insert("inferenceModels".to_string(), Value::Array(models));
    if CLIENT_EFFORTS.contains(&info.effort.as_str()) {
        cfg.insert(
            "defaultModelEffort".to_string(),
            Value::String(info.effort.clone()),
        );
    }
    write_json_file(&claude_3p_config_path(), &Value::Object(cfg), "  ", false).await?;

    // 3. 注册表
    write_json_file(
        &claude_3p_meta_path(),
        &json!({
            "appliedId": CLAUDE_3P_CONFIG_ID,
            "entries": [{ "id": CLAUDE_3P_CONFIG_ID, "name": "Kiro Manager Lite" }]
        }),
        "  ",
        false,
    )
    .await
}

pub(crate) async fn claude_app_applied(info: &ClientApplyInfo) -> bool {
    let Ok(mode) = read_json_object(&claude_3p_mode_path()).await else {
        return false;
    };
    if mode.get("deploymentMode").and_then(|v| v.as_str()) != Some("3p") {
        return false;
    }
    let content = read_text_if_exists(&claude_3p_config_path())
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    content.contains(&info.base_url)
}

pub(crate) async fn claude_app_running() -> bool {
    super::app_running("claudeApp", &["-x", "Claude"]).await
}

pub(crate) async fn open_claude_app() -> Result<(), String> {
    restart_mac_app(
        "Claude",
        "claudeApp",
        AppRef::Name("Claude"),
        &["-x", "Claude"],
        Some("代为重启目前只支持 macOS 和 Windows，请手动完全退出后重新打开 Claude"),
        None,
        Some("[Proxy] 已重启 Claude 桌面版"),
    )
    .await
}
