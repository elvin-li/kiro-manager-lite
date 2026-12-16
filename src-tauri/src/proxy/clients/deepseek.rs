use super::install::locate_cli_sync;
use super::{
    app_running, cli_invoke, home_dir, kiro_label, model_input_tokens, model_output_tokens,
    model_takes_images, open_in_terminal, ordered_models, restart_mac_app, AppRef, ClientApplyInfo,
    FALLBACK_INPUT_TOKENS, FALLBACK_OUTPUT_TOKENS,
};
use crate::store::get_proxy_client_backup;
use crate::utils::{read_text_if_exists, write_file_atomic};
use regex::Regex;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::LazyLock;

const DSH_PROFILE: &str = "kiro";
const DSH_DESKTOP_PROFILE: &str = "desktop";
const DSH_PROVIDER: &str = "kiro-manager-lite";
const DSH_MARKER: &str = "# 由 Kiro Manager Lite 写入";
const DSH_SEARCH_KEY_REF: &str = "KIRO_MANAGER_LITE_API_KEY";
const DSH_EFFORT_KEYS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];
const DSH_OWNED_IDS: &[&str] = &["agent-default-model", "llm-pi-ai", "web-search-deepseek"];

fn dsh_home() -> PathBuf {
    std::env::var("DSH_HOME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".dsh"))
}

fn dsh_profile_path(profile: &str) -> PathBuf {
    dsh_home()
        .join("profiles")
        .join(profile)
        .join("cordis.patch.yml")
}

fn dsh_credentials_path() -> PathBuf {
    dsh_home().join(".credentials.yaml")
}

pub(crate) fn dsh_installed() -> bool {
    dsh_home().exists()
}

pub(crate) fn dsh_desktop_ready() -> bool {
    dsh_home().join("profiles").join(DSH_DESKTOP_PROFILE).exists()
}

pub(crate) fn deepseek_files() -> Vec<String> {
    vec![
        dsh_profile_path(DSH_PROFILE).to_string_lossy().into_owned(),
        dsh_profile_path("web").to_string_lossy().into_owned(),
    ]
}

pub(crate) fn deepseek_display_files() -> Vec<String> {
    vec![dsh_profile_path(DSH_PROFILE).to_string_lossy().into_owned()]
}

pub(crate) fn deepseek_app_files() -> Vec<String> {
    vec![dsh_profile_path(DSH_DESKTOP_PROFILE)
        .to_string_lossy()
        .into_owned()]
}

fn yaml_string(value: &str) -> String {
    format!(
        r#""{}""#,
        value.replace('\\', "\\\\").replace('"', "\\\"")
    )
}

struct DshEffort {
    key: &'static str,
    wire: String,
}

fn dsh_efforts(options: Option<&[String]>) -> Vec<DshEffort> {
    let mut used = HashSet::from(["off"]);
    let mut out = Vec::new();
    for option in options.unwrap_or(&[]) {
        let key_str = if option == "none" {
            "minimal"
        } else {
            option.as_str()
        };
        let Some(&key) = DSH_EFFORT_KEYS.iter().find(|&&k| k == key_str) else {
            continue;
        };
        if !used.insert(key) {
            continue;
        }
        out.push(DshEffort {
            key,
            wire: option.clone(),
        });
    }
    out
}

async fn set_dsh_search_key(value: Option<&str>) -> Result<(), String> {
    let file = dsh_credentials_path();
    let existing = read_text_if_exists(&file)
        .await
        .map_err(|e| e.to_string())?;
    if existing.is_none() && value.is_none() {
        return Ok(());
    }

    static KEY_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"^\s+{DSH_SEARCH_KEY_REF}\s*:")).unwrap());
    static REFS_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^refs:\s*(\{\s*\})?\s*$").unwrap());
    static VERSION_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^version:").unwrap());
    static INDENTED_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s+\S").unwrap());

    let raw = existing.as_deref().unwrap_or("version: 1\n");
    let mut lines: Vec<String> = raw
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .filter(|line| !KEY_RE.is_match(line))
        .map(str::to_string)
        .collect();
    let refs_index = lines.iter().position(|line| REFS_RE.is_match(line));

    if let Some(val) = value {
        let entry = format!("  {DSH_SEARCH_KEY_REF}: {}", yaml_string(val));
        match refs_index {
            None => {
                let at = lines
                    .iter()
                    .position(|line| VERSION_RE.is_match(line))
                    .map(|i| i + 1)
                    .unwrap_or(0);
                lines.insert(at, entry);
                lines.insert(at, "refs:".to_string());
            }
            Some(idx) => {
                lines[idx] = "refs:".to_string();
                lines.insert(idx + 1, entry);
            }
        }
    } else if let Some(idx) = refs_index {
        let has_children = lines
            .get(idx + 1)
            .map(|next| INDENTED_RE.is_match(next))
            .unwrap_or(false);
        if !has_children {
            lines.remove(idx);
        }
    }

    let mut content = lines.join("\n");
    while content.ends_with('\n') {
        content.pop();
    }
    content.push('\n');
    write_file_atomic(&file, content.as_bytes(), Some(0o600))
        .await
        .map_err(|e| e.to_string())
}

pub(crate) async fn release_dsh_search_key(target: &str) -> Result<(), String> {
    let other = if target == "deepseek" {
        "deepseekApp"
    } else {
        "deepseek"
    };
    if get_proxy_client_backup(other).is_some() {
        return Ok(());
    }
    set_dsh_search_key(None).await
}

fn dsh_row_id(row: &str) -> Option<String> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"^(?:-\s+)?\s*id:\s*["']?([\w.-]+)"#).unwrap());
    for line in row.lines() {
        if let Some(caps) = RE.captures(line) {
            return Some(caps[1].to_string());
        }
    }
    None
}

fn foreign_dsh_rows(content: &str) -> Vec<String> {
    let mut rows: Vec<Vec<&str>> = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in content.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        if line.starts_with("- ") {
            if let Some(prev) = current.take() {
                rows.push(prev);
            }
            current = Some(vec![line]);
        } else if let Some(cur) = current.as_mut() {
            cur.push(line);
        }
    }
    if let Some(prev) = current {
        rows.push(prev);
    }

    rows.into_iter()
        .map(|lines| lines.join("\n").trim_end().to_string())
        .filter(|row| {
            dsh_row_id(row)
                .map(|id| !DSH_OWNED_IDS.contains(&id.as_str()))
                .unwrap_or(true)
        })
        .collect()
}

fn build_dsh_config(info: &ClientApplyInfo, profile: &str, existing: Option<&str>) -> String {
    let models = ordered_models(info);
    let mut model_lines = Vec::new();
    for m in &models {
        let input_type_list = if model_takes_images(m) {
            r#""text", "image""#
        } else {
            r#""text""#
        };
        model_lines.push(format!("          - id: {}", yaml_string(&m.model_id)));
        model_lines.push(format!("            name: {}", yaml_string(&kiro_label(m))));
        model_lines.push(format!(
            "            contextWindow: {}",
            model_input_tokens(m)
        ));
        model_lines.push(format!("            maxTokens: {}", model_output_tokens(m)));
        model_lines.push(format!("            input: [{input_type_list}]"));
        let efforts = dsh_efforts(m.effort.as_ref().map(|e| e.options.as_slice()));
        if !efforts.is_empty() {
            model_lines.push("            reasoningEfforts:".to_string());
            model_lines.push("              off:".to_string());
            for e in efforts {
                model_lines.push(format!("              {}: {}", e.key, e.wire));
            }
        }
    }

    let default_model = models
        .iter()
        .find(|m| m.model_id == info.model)
        .or_else(|| models.first());
    let default_id = default_model
        .map(|m| m.model_id.as_str())
        .unwrap_or(info.model.as_str());
    let default_efforts = dsh_efforts(
        default_model
            .and_then(|m| m.effort.as_ref())
            .map(|e| e.options.as_slice()),
    );
    let default_effort = default_efforts
        .iter()
        .find(|e| e.wire == info.effort)
        .map(|e| e.key);

    let mut lines = vec![
        format!("{DSH_MARKER}，在「本地反代」页面点「还原」即可撤销"),
        if profile == DSH_DESKTOP_PROFILE {
            "# 这是 DeepSeek Harness 桌面版读的 profile，改动会被它热重载，一般不用重启"
                .to_string()
        } else {
            format!("# 启动：dsh web --profile {profile}")
        },
        "- id: agent-default-model".to_string(),
        "  config:".to_string(),
        format!("    provider: {}", yaml_string(DSH_PROVIDER)),
        format!("    model: {}", yaml_string(default_id)),
    ];
    if let Some(eff) = default_effort {
        lines.push(format!("    reasoningEffort: {}", yaml_string(eff)));
    }
    lines.extend([
        "- id: llm-pi-ai".to_string(),
        "  config:".to_string(),
        "    providers:".to_string(),
        format!("      {DSH_PROVIDER}:"),
        r#"        displayName: "Kiro Manager Lite""#.to_string(),
        "        api: openai-completions".to_string(),
        format!("        baseURL: {}", yaml_string(&format!("{}/v1", info.base_url))),
        "        headers:".to_string(),
        format!(
            "          Authorization: {}",
            yaml_string(&format!("Bearer {}", info.api_key))
        ),
        "        compat:".to_string(),
        "          supportsDeveloperRole: false".to_string(),
        "          maxTokensField: max_tokens".to_string(),
        format!("        defaultContextWindow: {FALLBACK_INPUT_TOKENS}"),
        format!("        defaultMaxTokens: {FALLBACK_OUTPUT_TOKENS}"),
        "        models:".to_string(),
    ]);
    lines.extend(model_lines);
    lines.extend([
        "- id: web-search-deepseek".to_string(),
        "  config:".to_string(),
        format!("    apiKeyEnv: {DSH_SEARCH_KEY_REF}"),
        format!("    baseURL: {}", yaml_string(&format!("{}/v1", info.base_url))),
    ]);
    lines.extend(foreign_dsh_rows(existing.unwrap_or("")));
    lines.push(String::new());
    lines.join("\n")
}

async fn write_dsh_profile(info: &ClientApplyInfo, profile: &str) -> Result<(), String> {
    let file = dsh_profile_path(profile);
    let existing = read_text_if_exists(&file)
        .await
        .map_err(|e| e.to_string())?;
    set_dsh_search_key(Some(&info.api_key)).await?;
    let content = build_dsh_config(info, profile, existing.as_deref());
    write_file_atomic(&file, content.as_bytes(), None)
        .await
        .map_err(|e| e.to_string())
}

pub(crate) async fn apply_deepseek(info: &ClientApplyInfo) -> Result<(), String> {
    write_dsh_profile(info, DSH_PROFILE).await?;
    let web_path = dsh_profile_path("web");
    let existing = read_text_if_exists(&web_path)
        .await
        .map_err(|e| e.to_string())?;
    let should_write_web = match existing {
        None => true,
        Some(text) => text.contains(DSH_MARKER),
    };
    if should_write_web {
        write_dsh_profile(info, "web").await?;
    }
    Ok(())
}

pub(crate) async fn apply_deepseek_app(info: &ClientApplyInfo) -> Result<(), String> {
    write_dsh_profile(info, DSH_DESKTOP_PROFILE).await
}

async fn dsh_profile_applied(profile: &str, info: &ClientApplyInfo) -> bool {
    let content = read_text_if_exists(&dsh_profile_path(profile))
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    content.contains(DSH_MARKER) && content.contains(&info.base_url)
}

pub(crate) async fn deepseek_applied(info: &ClientApplyInfo) -> bool {
    dsh_profile_applied(DSH_PROFILE, info).await
}

pub(crate) async fn deepseek_app_applied(info: &ClientApplyInfo) -> bool {
    dsh_profile_applied(DSH_DESKTOP_PROFILE, info).await
}

pub(crate) async fn deepseek_app_running() -> bool {
    app_running("deepseekApp", &["-x", "DeepSeek Harness"]).await
}

pub(crate) async fn open_deepseek_app() -> Result<(), String> {
    restart_mac_app(
        "DeepSeek Harness",
        "deepseekApp",
        AppRef::Name("DeepSeek Harness"),
        &["-x", "DeepSeek Harness"],
        Some("代为重启目前只支持 macOS 和 Windows，请手动退出后重新打开 DeepSeek Harness"),
        None,
        Some("[Proxy] 已重启 DeepSeek Harness 桌面版"),
    )
    .await
}

pub(crate) async fn deepseek_command() -> String {
    let web = read_text_if_exists(&dsh_profile_path("web"))
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let dsh = if locate_cli_sync("deepseek").path.is_some() {
        cli_invoke("deepseek", "dsh")
    } else {
        "npx -y @deepseek-ai/dsh".to_string()
    };
    if web.contains(DSH_MARKER) {
        format!("{dsh} web")
    } else {
        format!("{dsh} web --profile {DSH_PROFILE}")
    }
}

pub(crate) async fn open_deepseek() -> Result<(), String> {
    let cmd = deepseek_command().await;
    open_in_terminal(&cmd).await
}
