use super::install::locate_cli_sync;
use super::{
    app_running, cli_invoke, default_effort_of, eol_of, home_dir, kiro_label, model_input_tokens,
    open_in_terminal, run_cmd, win_spawnable, write_json_file, ClientApplyInfo,
};
use crate::logging::log;
use crate::store::{
    get_proxy_client_backup, get_proxy_codex_template, set_proxy_codex_template,
};
use crate::types::KiroModelInfo;
use crate::util_child_env::apply_clean_env;
use crate::utils::{read_text_if_exists, write_file_atomic};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::Duration;

pub(crate) const CODEX_PROVIDER: &str = "Kiro-Manager-Lite";
const LEGACY_CODEX_NAMES: &[&str] = &["kml"];

const MANAGED_BEGIN: &str = "# >>> Kiro Manager Lite（本地反代）";
const MANAGED_END: &str = "# <<< Kiro Manager Lite";
const MANAGED_COMMENTS: &[&str] = &[
    "# 桌面版只认全局默认 provider，所以这几行是全局生效的；",
    "# 命令行版可以用 --profile 覆盖。在「本地反代」页面点「还原」即可撤销。",
];
const MANAGED_ROOT_KEYS: &[&str] = &["model", "model_provider", "web_search"];

/// Codex 的配置目录：尊重 CODEX_HOME，ChatGPT 桌面客户端也用这个变量
fn codex_home() -> PathBuf {
    std::env::var("CODEX_HOME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".codex"))
}

pub(crate) fn codex_config_path() -> PathBuf {
    codex_home().join("config.toml")
}

fn codex_profile_path() -> PathBuf {
    codex_home().join(format!("{CODEX_PROVIDER}.config.toml"))
}

pub(crate) fn codex_catalog_path() -> PathBuf {
    codex_home().join(format!("{CODEX_PROVIDER}.models.json"))
}

fn legacy_codex_files() -> Vec<PathBuf> {
    let dir = codex_home();
    let mut out = Vec::new();
    for name in LEGACY_CODEX_NAMES {
        out.push(dir.join(format!("{name}.config.toml")));
        out.push(dir.join(format!("{name}.models.json")));
    }
    out
}

pub(crate) fn codex_files() -> Vec<String> {
    let mut out = vec![
        codex_profile_path().to_string_lossy().into_owned(),
        codex_catalog_path().to_string_lossy().into_owned(),
    ];
    for f in legacy_codex_files() {
        out.push(f.to_string_lossy().into_owned());
    }
    out
}

pub(crate) fn codex_display_files() -> Vec<String> {
    vec![
        codex_profile_path().to_string_lossy().into_owned(),
        codex_catalog_path().to_string_lossy().into_owned(),
    ]
}

pub(crate) fn codex_app_files() -> Vec<String> {
    vec![
        codex_config_path().to_string_lossy().into_owned(),
        codex_catalog_path().to_string_lossy().into_owned(),
    ]
}

// ============ TOML 按行处理 ============

pub(crate) fn toml_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn remove_section(content: &str, section: &str) -> String {
    let newline = eol_of(content);
    let escaped = regex::escape(section);
    let pat = format!(r#"^\s*\[({escaped}|"{escaped}")\]\s*$"#);
    let re = Regex::new(&pat).unwrap();
    let mut out = Vec::new();
    let mut skipping = false;
    if !content.is_empty() {
        for line in content.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
            if re.is_match(line) {
                skipping = true;
                continue;
            }
            if skipping && line.trim_start().starts_with('[') {
                skipping = false;
            }
            if !skipping {
                out.push(line);
            }
        }
    }
    out.join(newline).trim_end().to_string()
}

pub(crate) fn strip_sections(content: &str) -> String {
    let lines: Vec<&str> = content
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let end = lines
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .unwrap_or(lines.len());
    lines[..end].join("\n")
}

fn root_key_line(content: &str, key: &str) -> Option<String> {
    let root = strip_sections(content);
    let pat = format!(r"^\s*{}\s*=", regex::escape(key));
    let re = Regex::new(&pat).unwrap();
    root.lines()
        .find(|line| re.is_match(line))
        .map(|s| s.to_string())
}

fn strip_managed_block(content: &str) -> String {
    let pat = format!(
        r"(?s)\n*{}[\s\S]*?{}[^\n]*\n?",
        regex::escape(MANAGED_BEGIN),
        regex::escape(MANAGED_END)
    );
    let re = Regex::new(&pat).unwrap();
    let stripped = re.replace_all(content, "\n");
    let newline = eol_of(content);
    stripped
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .filter(|line| *line != MANAGED_BEGIN && !MANAGED_COMMENTS.contains(line))
        .collect::<Vec<_>>()
        .join(newline)
}

fn remove_root_key(content: &str, key: &str) -> String {
    let newline = eol_of(content);
    let lines: Vec<&str> = content
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let end = lines
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .unwrap_or(lines.len());
    let pat = format!(r"^\s*{}\s*=", regex::escape(key));
    let re = Regex::new(&pat).unwrap();
    let kept: Vec<&str> = lines
        .into_iter()
        .enumerate()
        .filter(|(idx, line)| *idx >= end || !re.is_match(line))
        .map(|(_, line)| line)
        .collect();
    kept.join(newline)
}

fn insert_before_sections(content: &str, middle: &str, newline: &str) -> String {
    let lines: Vec<&str> = content
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let section_index = lines.iter().position(|l| l.trim_start().starts_with('['));
    let (head_slice, tail) = match section_index {
        Some(idx) => (&lines[..idx], lines[idx..].join(newline)),
        None => (&lines[..], String::new()),
    };
    let head = head_slice.join(newline).trim_end().to_string();
    let parts: Vec<&str> = [head.as_str(), middle, tail.as_str()]
        .into_iter()
        .filter(|p| !p.trim().is_empty())
        .collect();
    parts.join(&format!("{newline}{newline}"))
}

fn codex_provider_lines(info: &ClientApplyInfo) -> Vec<String> {
    vec![
        format!(r#"model = "{}""#, toml_string(&info.model)),
        format!(r#"model_provider = "{CODEX_PROVIDER}""#),
        r#"web_search = "live""#.to_string(),
        String::new(),
        format!("[model_providers.{CODEX_PROVIDER}]"),
        r#"name = "Kiro Manager Lite""#.to_string(),
        format!(r#"base_url = "{}/v1""#, toml_string(&info.base_url)),
        r#"wire_api = "responses""#.to_string(),
        "supports_standalone_web_search = true".to_string(),
        format!(
            r#"http_headers = {{ Authorization = "Bearer {}" }}"#,
            toml_string(&info.api_key)
        ),
    ]
}

// ============ Codex 模型目录 ============

fn codex_binary_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push_unique = |p: PathBuf| {
        if seen.insert(p.clone()) {
            out.push(p);
        }
    };

    if let Some(located) = locate_cli_sync("codex").path {
        push_unique(PathBuf::from(located));
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        let exe_name = if cfg!(target_os = "windows") {
            "codex.exe"
        } else {
            "codex"
        };
        for dir in std::env::split_paths(&path_os) {
            if !dir.as_os_str().is_empty() {
                push_unique(dir.join(exe_name));
            }
        }
    }
    if cfg!(target_os = "macos") {
        let bundled = "ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex";
        push_unique(PathBuf::from("/Applications").join(bundled));
        push_unique(home_dir().join("Applications").join(bundled));
        push_unique(PathBuf::from("/opt/homebrew/bin/codex"));
        push_unique(PathBuf::from("/usr/local/bin/codex"));
    } else if !cfg!(target_os = "windows") {
        push_unique(PathBuf::from("/usr/local/bin/codex"));
        push_unique(PathBuf::from("/usr/bin/codex"));
    }
    push_unique(home_dir().join(".npm-global").join("bin").join("codex"));
    out
}

async fn run_codex(binary: &Path, args: &[&str]) -> Result<String, String> {
    let bin_str = binary.to_string_lossy().into_owned();
    let (file, final_args, raw_cmdline) = win_spawnable(&bin_str, args);
    let mut cmd = tokio::process::Command::new(&file);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Some(raw) = raw_cmdline {
            cmd.raw_arg(raw);
        } else {
            cmd.args(&final_args);
        }
        cmd.creation_flags(0x08000000);
    }
    #[cfg(not(windows))]
    {
        let _ = raw_cmdline;
        cmd.args(&final_args);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    crate::util_child_env::apply_clean_env_tokio(&mut cmd);

    let output = tokio::time::timeout(Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| "codex 执行超时".to_string())?
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = if stderr.trim().is_empty() {
            format!("exit code {:?}", output.status.code())
        } else {
            stderr.trim().chars().take(300).collect()
        };
        return Err(msg);
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn codex_template_model() -> Option<(PathBuf, Map<String, Value>)> {
    for binary in codex_binary_candidates() {
        if !binary.is_file() {
            continue;
        }
        let Ok(stdout) = run_codex(
            &binary,
            &["debug", "models", "-c", "model_provider=openai"],
        )
        .await
        else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(&stdout) else {
            continue;
        };
        let Some(models) = parsed.get("models").and_then(|v| v.as_array()) else {
            continue;
        };
        let mut visible: Vec<&Map<String, Value>> = models
            .iter()
            .filter_map(|v| v.as_object())
            .filter(|m| m.get("visibility").and_then(|v| v.as_str()) == Some("list"))
            .collect();
        visible.sort_by_key(|m| {
            m.get("priority")
                .and_then(|v| v.as_f64())
                .unwrap_or(99.0) as i64
        });
        let native = visible
            .iter()
            .find(|m| matches!(m.get("tool_mode"), None | Some(Value::Null)))
            .copied();
        if let Some(picked) = native.or_else(|| visible.first().copied()) {
            return Some((binary, picked.clone()));
        }
    }
    None
}

pub(crate) fn kiro_display_name(id: &str) -> String {
    if id == "auto" {
        return "Kiro Auto".to_string();
    }
    let replaced = if let Some(rest) = id.strip_prefix("claude-") {
        format!("Claude {rest}")
    } else {
        id.to_string()
    }
    .replace('-', " ");

    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b([a-z])").unwrap());
    RE.replace_all(&replaced, |caps: &regex::Captures| {
        caps[1].to_ascii_uppercase()
    })
    .into_owned()
}

fn vendor_of(id: &str) -> &'static str {
    if id.starts_with("claude") {
        "an Anthropic Claude model"
    } else if id.starts_with("gpt") {
        "an OpenAI GPT model"
    } else if id == "auto" {
        "automatically selected by Kiro"
    } else {
        "a model"
    }
}

fn rewrite_identity(text: &Value, id: &str, name: &str) -> Value {
    let Some(s) = text.as_str() else {
        return text.clone();
    };
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"based on GPT-\d+(?:\.\d+)*(?:-[A-Za-z]+)?").unwrap());
    let replacement = format!("powered by {name} ({}, served through Kiro)", vendor_of(id));
    Value::String(RE.replace_all(s, replacement.as_str()).into_owned())
}

fn effort_description(effort: &str) -> &str {
    match effort {
        "none" => "不推理，最快",
        "minimal" => "极少推理",
        "low" => "轻量推理，响应快",
        "medium" => "均衡",
        "high" => "深入推理",
        "xhigh" => "更深入的推理",
        "max" => "最强推理，最慢、消耗最多",
        other => other,
    }
}

struct CodexEffortSpec {
    levels: Vec<Value>,
    level: String,
    updatable: bool,
}

fn codex_effort(
    model: &KiroModelInfo,
    default_model: &str,
    default_effort: &str,
) -> CodexEffortSpec {
    let options = model
        .effort
        .as_ref()
        .map(|e| e.options.as_slice())
        .unwrap_or(&[]);
    if options.is_empty() {
        return CodexEffortSpec {
            levels: vec![json!({ "effort": "medium", "description": "该模型没有可调档位" })],
            level: "medium".to_string(),
            updatable: false,
        };
    }
    let configured = if default_model == model.model_id
        && options.iter().any(|o| o == default_effort)
    {
        Some(default_effort.to_string())
    } else {
        None
    };
    let fallback = default_effort_of(model, options);
    let upstream_default = model
        .effort
        .as_ref()
        .and_then(|e| e.default.as_deref());
    let levels = options
        .iter()
        .map(|effort| {
            let suffix = if upstream_default == Some(effort.as_str()) {
                "（上游默认）"
            } else {
                ""
            };
            json!({
                "effort": effort,
                "description": format!("{}{suffix}", effort_description(effort))
            })
        })
        .collect();
    CodexEffortSpec {
        levels,
        level: configured.unwrap_or(fallback),
        updatable: true,
    }
}

pub fn build_codex_catalog(
    template: &Map<String, Value>,
    list: &[KiroModelInfo],
    default_model: &str,
    default_effort: &str,
) -> Value {
    let models: Vec<Value> = list
        .iter()
        .enumerate()
        .map(|(index, model)| {
            let effort = codex_effort(model, default_model, default_effort);
            let id = &model.model_id;
            let name = model
                .model_name
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| kiro_display_name(id));

            let mut entry = template.clone();
            if let Some(Value::Object(mut messages)) = entry.get("model_messages").cloned() {
                if let Some(instr) = messages.get("instructions_template") {
                    let rewritten = rewrite_identity(instr, id, &name);
                    messages.insert("instructions_template".to_string(), rewritten);
                }
                entry.insert("model_messages".to_string(), Value::Object(messages));
            }

            let rate = model
                .rate
                .map(|r| format!("，{r}x 积分"))
                .unwrap_or_default();
            let desc = if id == "auto" {
                "由 Kiro 按任务自动选择模型".to_string()
            } else {
                format!("经 Kiro Manager Lite 本地反代{rate}")
            };

            entry.insert("slug".to_string(), Value::String(id.clone()));
            entry.insert("display_name".to_string(), Value::String(kiro_label(model)));
            entry.insert("description".to_string(), Value::String(desc));
            entry.insert("visibility".to_string(), Value::String("list".to_string()));
            entry.insert("priority".to_string(), json!(index + 1));

            let ctx = model_input_tokens(model);
            entry.insert("context_window".to_string(), json!(ctx));
            entry.insert("max_context_window".to_string(), json!(ctx));
            entry.insert("auto_compact_token_limit".to_string(), Value::Null);

            if let Some(base_instr) = entry.get("base_instructions").cloned() {
                entry.insert(
                    "base_instructions".to_string(),
                    rewrite_identity(&base_instr, id, &name),
                );
            }

            entry.insert(
                "supported_reasoning_levels".to_string(),
                Value::Array(effort.levels),
            );
            entry.insert(
                "default_reasoning_level".to_string(),
                Value::String(effort.level),
            );
            entry.insert(
                "supports_reasoning_effort_updates".to_string(),
                Value::Bool(effort.updatable),
            );

            entry.insert("prefer_websockets".to_string(), Value::Bool(false));
            entry.insert("use_responses_lite".to_string(), Value::Bool(false));
            entry.insert(
                "supports_reasoning_summaries".to_string(),
                Value::Bool(false),
            );
            entry.insert(
                "supports_reasoning_summary_parameter".to_string(),
                Value::Bool(false),
            );
            entry.insert(
                "default_reasoning_summary".to_string(),
                Value::String("none".to_string()),
            );
            entry.insert("service_tiers".to_string(), json!([]));
            entry.insert("additional_speed_tiers".to_string(), json!([]));
            entry.insert("default_service_tier".to_string(), Value::Null);
            entry.insert("available_in_plans".to_string(), json!([]));
            entry.insert("availability_nux".to_string(), Value::Null);
            entry.insert("upgrade".to_string(), Value::Null);

            entry.remove("tool_mode");
            Value::Object(entry)
        })
        .collect();

    json!({ "models": models })
}

pub fn read_codex_template() -> Option<Map<String, Value>> {
    get_proxy_codex_template()
}

async fn write_codex_catalog(
    models: &[KiroModelInfo],
    default_model: &str,
    default_effort: &str,
) -> bool {
    let Some((binary, template)) = codex_template_model().await else {
        return false;
    };
    let file = codex_catalog_path();
    let catalog = build_codex_catalog(&template, models, default_model, default_effort);
    if write_json_file(&file, &catalog, "  ", false).await.is_err() {
        return false;
    }
    let catalog_arg = format!(
        r#"model_catalog_json="{}""#,
        toml_string(&file.to_string_lossy())
    );
    match run_codex(
        &binary,
        &[
            "debug",
            "models",
            "-c",
            &catalog_arg,
            "-c",
            r#"model_provider="openai""#,
        ],
    )
    .await
    {
        Ok(stdout) => {
            if let Ok(rendered) = serde_json::from_str::<Value>(&stdout) {
                let first_id = models.first().map(|m| m.model_id.as_str());
                let valid = first_id
                    .and_then(|id| {
                        rendered.get("models")?.as_array().map(|arr| {
                            arr.iter()
                                .any(|m| m.get("slug").and_then(|v| v.as_str()) == Some(id))
                        })
                    })
                    .unwrap_or(false);
                if valid {
                    set_proxy_codex_template(Some(template));
                    return true;
                }
            }
        }
        Err(err) => {
            log(
                "warn",
                &format!("[Proxy] Codex 不接受生成的模型目录，已退回单模型配置：{err}"),
            );
        }
    }
    let _ = tokio::fs::remove_file(&file).await;
    set_proxy_codex_template(None);
    false
}

/// 模型列表刷新后同步更新目录文件
pub async fn sync_codex_catalog_file(models: &[KiroModelInfo], model: &str, effort: &str) {
    let Some(template) = get_proxy_codex_template() else {
        return;
    };
    let file = codex_catalog_path();
    if !file.exists() {
        return;
    }
    let catalog = build_codex_catalog(&template, models, model, effort);
    let _ = write_json_file(&file, &catalog, "  ", false).await;
}

// ============ Codex CLI & 桌面版 ============

fn codex_our_provider_regex() -> &'static Regex {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        let pat = format!(
            r#"(?m)^\s*model_provider\s*=\s*"{}""#,
            regex::escape(CODEX_PROVIDER)
        );
        Regex::new(&pat).unwrap()
    });
    &RE
}

fn legacy_marker_regex() -> &'static Regex {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^# 以下两段由 Kiro Manager Lite 写入.*\r?\n?").unwrap());
    &RE
}

pub(crate) async fn apply_codex_app(info: &ClientApplyInfo) -> Result<(), String> {
    let file = codex_config_path();
    let existing = read_text_if_exists(&file)
        .await
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let newline = eol_of(&existing);

    let mut content = strip_managed_block(&existing);
    for key in MANAGED_ROOT_KEYS {
        content = remove_root_key(&content, key);
    }
    content = remove_section(&content, &format!("model_providers.{CODEX_PROVIDER}"));

    let mut block_lines: Vec<String> = Vec::new();
    block_lines.push(MANAGED_BEGIN.to_string());
    for c in MANAGED_COMMENTS {
        block_lines.push((*c).to_string());
    }
    block_lines.extend(codex_provider_lines(info));
    block_lines.push(MANAGED_END.to_string());
    let block = block_lines.join(newline);

    let body = insert_before_sections(&content, &block, newline);
    let payload = format!("{body}{newline}");
    write_file_atomic(&file, payload.as_bytes(), None)
        .await
        .map_err(|e| e.to_string())?;

    write_codex_catalog(&info.models, &info.model, &info.effort).await;
    Ok(())
}

pub(crate) async fn restore_codex_app() -> Result<(), String> {
    let file = codex_config_path();
    let Some(current) = read_text_if_exists(&file).await.map_err(|e| e.to_string())? else {
        return Ok(());
    };
    let file_str = file.to_string_lossy().into_owned();
    let snapshot = get_proxy_client_backup("codexApp")
        .and_then(|b| b.files.into_iter().find(|f| f.path == file_str));
    let newline = eol_of(&current);

    let mut content = strip_managed_block(&current);
    for key in MANAGED_ROOT_KEYS {
        content = remove_root_key(&content, key);
    }
    content = remove_section(&content, &format!("model_providers.{CODEX_PROVIDER}"));

    let previous = match snapshot.as_ref() {
        Some(snap) if snap.existed => MANAGED_ROOT_KEYS
            .iter()
            .filter_map(|key| root_key_line(&snap.content, key))
            .collect::<Vec<_>>()
            .join(newline),
        _ => String::new(),
    };
    if !previous.is_empty() {
        content = insert_before_sections(&content, &previous, newline);
    }

    let existed_before = snapshot.as_ref().map(|s| s.existed).unwrap_or(false);
    if !existed_before && content.trim().is_empty() {
        let _ = tokio::fs::remove_file(&file).await;
        return Ok(());
    }
    let payload = format!("{}{newline}", content.trim_end());
    write_file_atomic(&file, payload.as_bytes(), None)
        .await
        .map_err(|e| e.to_string())
}

pub(crate) async fn codex_app_applied(info: &ClientApplyInfo) -> bool {
    let content = read_text_if_exists(&codex_config_path())
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    if content.is_empty() {
        return false;
    }
    let root = strip_sections(&content);
    codex_our_provider_regex().is_match(&root)
        && content.contains(&format!("{}/v1", info.base_url))
}

pub(crate) async fn apply_codex(info: &ClientApplyInfo) -> Result<(), String> {
    let config_file = codex_config_path();
    if let Some(existing) = read_text_if_exists(&config_file)
        .await
        .map_err(|e| e.to_string())?
    {
        let mut cleaned = legacy_marker_regex().replace_all(&existing, "").into_owned();
        let desktop_owned = codex_our_provider_regex().is_match(&strip_sections(&existing));
        for name in std::iter::once(CODEX_PROVIDER).chain(LEGACY_CODEX_NAMES.iter().copied()) {
            cleaned = remove_section(&cleaned, &format!("profiles.{name}"));
            if name == CODEX_PROVIDER && desktop_owned {
                continue;
            }
            cleaned = remove_section(&cleaned, &format!("model_providers.{name}"));
        }
        let newline = eol_of(&existing);
        if cleaned.trim_end() != existing.trim_end() {
            let payload = format!("{}{newline}", cleaned.trim_end());
            write_file_atomic(&config_file, payload.as_bytes(), None)
                .await
                .map_err(|e| e.to_string())?;
        }
    }

    for file in legacy_codex_files() {
        if let Ok(Some(text)) = read_text_if_exists(&file).await {
            let is_json = file.extension().and_then(|e| e.to_str()) == Some("json");
            let ours = if is_json {
                text.contains("经 Kiro Manager Lite 本地反代")
            } else {
                text.contains("Kiro Manager Lite")
            };
            if ours {
                let _ = tokio::fs::remove_file(&file).await;
            }
        }
    }

    write_codex_catalog(&info.models, &info.model, &info.effort).await;

    let mut lines = vec![
        format!("# 由 Kiro Manager Lite 写入，使用：codex --profile {CODEX_PROVIDER}"),
        "# 在「本地反代」页面点「还原」即可撤销".to_string(),
    ];
    lines.extend(codex_provider_lines(info));
    lines.push(String::new());
    let content = lines.join("\n");
    write_file_atomic(&codex_profile_path(), content.as_bytes(), None)
        .await
        .map_err(|e| e.to_string())
}

pub(crate) async fn codex_applied(info: &ClientApplyInfo) -> bool {
    let content = read_text_if_exists(&codex_profile_path())
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    content.contains(&format!("[model_providers.{CODEX_PROVIDER}]"))
        && content.contains(&format!("{}/v1", info.base_url))
        && content.contains(r#"wire_api = "responses""#)
}

pub(crate) async fn codex_warning() -> Option<String> {
    let content = read_text_if_exists(&codex_config_path())
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    if content.is_empty() {
        return None;
    }
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?m)^\s*model_provider\s*=\s*"([^"]+)""#).unwrap());
    let root = strip_sections(&content);
    let provider = RE.captures(&root)?.get(1)?.as_str();
    if provider.is_empty() || provider == "openai" || provider == CODEX_PROVIDER {
        return None;
    }
    Some(format!(
        r#"config.toml 里全局 model_provider = "{provider}"，不带 --profile 时会走它而不是本反代。"#
    ))
}

pub(crate) fn codex_command() -> String {
    format!("{} --profile {CODEX_PROVIDER}", cli_invoke("codex", "codex"))
}

pub(crate) async fn open_codex() -> Result<(), String> {
    open_in_terminal(&codex_command()).await
}

pub(crate) async fn codex_app_running() -> bool {
    app_running("codexApp", &["-x", "ChatGPT"]).await
}

pub(crate) async fn quit_codex_app() -> Result<bool, String> {
    if !codex_app_running().await {
        return Ok(false);
    }
    if cfg!(target_os = "windows") {
        let exe = super::require_app("codexApp").await?;
        let res = super::quit_win_app(&exe).await;
        if res == "failed" {
            return Err("Codex 桌面版没能自动退出，请手动完全退出后重试".to_string());
        }
        super::invalidate_win_proc_cache();
        return Ok(true);
    }
    let _ = run_cmd(
        "osascript",
        &["-e", r#"tell application id "com.openai.codex" to quit"#],
        15_000,
    )
    .await;
    for _ in 0..24 {
        if !codex_app_running().await {
            return Ok(true);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err("Codex 桌面版没能自动退出，请手动完全退出（Cmd+Q）后重试".to_string())
}

pub(crate) async fn launch_codex_app() -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err(
            "代为启动目前只支持 macOS，请手动完全退出后重新打开 Codex 桌面版".to_string(),
        );
    }
    let app = super::install::locate_client("codexApp").await.path;
    let binary = app
        .map(|a| Path::new(&a).join("Contents").join("MacOS").join("ChatGPT"))
        .filter(|p| p.exists())
        .ok_or_else(|| {
            "没有找到 ChatGPT.app（Codex 桌面版），请确认它安装在「应用程序」里".to_string()
        })?;

    quit_codex_app().await?;

    let mut cmd = Command::new(&binary);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    apply_clean_env(&mut cmd);
    cmd.spawn()
        .map_err(|e| format!("无法启动 Codex 桌面版：{e}"))?;
    log(
        "info",
        &format!("[Proxy] 已启动 Codex 桌面版：{}", binary.display()),
    );
    Ok(())
}
