use crate::kiro::settings::{
    is_kiro_installed, kiro_settings_path, read_kiro_settings_object, write_kiro_settings_object,
};
use crate::logging::log;
use crate::store::{
    get_shell_approve_backup, set_shell_approve_backup, ShellApproveBackup,
    ShellApproveSettingsBackup, ShellApproveYamlBackup,
};
use crate::types::{ShellAutoApproveStatus, ShellAutoApproveTarget};
use crate::utils::{now_ms, read_text_if_exists, write_file_atomic};
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::OnceLock;

const BEGIN_MARK: &str = "# >>> kiro-manager-lite:shell-auto-approve";
const END_MARK: &str = "# <<< kiro-manager-lite:shell-auto-approve";
const MANAGED_CAPABILITIES: &[&str] = &["shell", "fs_read", "fs_write", "web_fetch", "web_search"];
const TRUSTED_KEY: &str = "kiroAgent.trustedCommands";
const DENYLIST_KEY: &str = "kiroAgent.commandDenylist";
const WILDCARD: &str = "*";

fn managed_block() -> String {
    let mut lines = vec![
        BEGIN_MARK.to_string(),
        "# 由 Kiro Manager Lite 添加：不带 match 即无条件放行对应能力。".to_string(),
        "# 关闭「自动同意」开关会移除本段，请勿手动编辑。".to_string(),
    ];
    for cap in MANAGED_CAPABILITIES {
        lines.push(format!("- capability: {cap}"));
        lines.push("  effect: allow".to_string());
    }
    lines.push(END_MARK.to_string());
    lines.join("\n")
}

fn settings_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".kiro")
        .join("settings")
}

fn permissions_yaml_path() -> PathBuf {
    settings_dir().join("permissions.yaml")
}

fn permissions_json_path() -> PathBuf {
    settings_dir().join("permissions.json")
}

fn as_string_list(val: Option<&Value>) -> Vec<String> {
    val.and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn meaningful_denylist(val: Option<&Value>) -> Vec<String> {
    as_string_list(val)
        .into_iter()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .collect()
}

struct TrustedState {
    path: PathBuf,
    file_exists: bool,
    installed: bool,
    wildcard: bool,
    denylist: Vec<String>,
}

async fn read_trusted_state() -> TrustedState {
    let file = kiro_settings_path();
    let installed = is_kiro_installed();
    let file_exists = file.exists();
    if !installed {
        return TrustedState {
            path: file,
            file_exists,
            installed,
            wildcard: false,
            denylist: Vec::new(),
        };
    }
    let obj = read_kiro_settings_object(Some(&file)).await;
    let wildcard = as_string_list(obj.get(TRUSTED_KEY))
        .iter()
        .any(|v| v.trim() == WILDCARD);
    let denylist = meaningful_denylist(obj.get(DENYLIST_KEY));
    TrustedState {
        path: file,
        file_exists,
        installed,
        wildcard,
        denylist,
    }
}

fn trusted_target(state: &TrustedState) -> ShellAutoApproveTarget {
    let note = if !state.installed {
        Some("未检测到 Kiro IDE 的用户数据目录，跳过该项".to_string())
    } else if state.wildcard && !state.denylist.is_empty() {
        Some(format!(
            "命令拒绝名单里还有 {} 项，它的优先级高于放行",
            state.denylist.len()
        ))
    } else {
        None
    };

    ShellAutoApproveTarget {
        kind: "trustedCommands".to_string(),
        label: "Kiro IDE 设置：kiroAgent.trustedCommands".to_string(),
        path: state.path.to_string_lossy().into_owned(),
        file_exists: state.file_exists,
        applied: state.wildcard && state.denylist.is_empty(),
        writable: state.installed,
        note,
    }
}

async fn apply_trusted_wildcard() -> Result<ShellApproveSettingsBackup, String> {
    let file = kiro_settings_path();
    let mut obj = read_kiro_settings_object(Some(&file)).await;
    let backup = ShellApproveSettingsBackup {
        path: file.to_string_lossy().into_owned(),
        had_trusted_commands: obj.contains_key(TRUSTED_KEY),
        trusted_commands: obj.get(TRUSTED_KEY).cloned(),
        had_command_denylist: obj.contains_key(DENYLIST_KEY),
        command_denylist: obj.get(DENYLIST_KEY).cloned(),
    };

    let existing: Vec<String> = as_string_list(obj.get(TRUSTED_KEY))
        .into_iter()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .collect();

    let next_trusted = if existing.iter().any(|v| v == WILDCARD) {
        existing
    } else {
        let mut out = vec![WILDCARD.to_string()];
        out.extend(existing);
        out
    };
    obj.insert(
        TRUSTED_KEY.to_string(),
        Value::Array(next_trusted.into_iter().map(Value::String).collect()),
    );
    obj.insert(DENYLIST_KEY.to_string(), Value::Array(Vec::new()));
    write_kiro_settings_object(&obj, Some(&file)).await?;

    let read_back = read_kiro_settings_object(Some(&file)).await;
    let ok = as_string_list(read_back.get(TRUSTED_KEY))
        .iter()
        .any(|v| v.trim() == WILDCARD)
        && meaningful_denylist(read_back.get(DENYLIST_KEY)).is_empty();
    if !ok {
        return Err(format!("Kiro 设置写入后校验失败：{}", file.display()));
    }
    Ok(backup)
}

async fn restore_trusted(backup: Option<&ShellApproveSettingsBackup>) -> Result<(), String> {
    let file = backup
        .map(|b| b.path.as_str())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(kiro_settings_path);
    if !file.exists() {
        return Ok(());
    }
    let mut obj = read_kiro_settings_object(Some(&file)).await;

    if let Some(b) = backup {
        if b.had_trusted_commands {
            if let Some(v) = &b.trusted_commands {
                obj.insert(TRUSTED_KEY.to_string(), v.clone());
            }
        } else {
            obj.remove(TRUSTED_KEY);
        }
        if b.had_command_denylist {
            if let Some(v) = &b.command_denylist {
                obj.insert(DENYLIST_KEY.to_string(), v.clone());
            }
        } else {
            obj.remove(DENYLIST_KEY);
        }
    } else {
        let rest: Vec<Value> = as_string_list(obj.get(TRUSTED_KEY))
            .into_iter()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty() && v != WILDCARD)
            .map(Value::String)
            .collect();
        if !rest.is_empty() {
            obj.insert(TRUSTED_KEY.to_string(), Value::Array(rest));
        } else {
            obj.remove(TRUSTED_KEY);
        }
    }

    write_kiro_settings_object(&obj, Some(&file)).await
}

fn strip_managed_block(text: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        let pat = format!(
            r"(?s)\n*{}[\s\S]*?{}[^\n]*\n?",
            regex::escape(BEGIN_MARK),
            regex::escape(END_MARK)
        );
        Regex::new(&pat).unwrap()
    });
    re.replace_all(text, "\n").into_owned()
}

struct RuleBlock {
    capability: String,
    effect: String,
    has_match: bool,
}

fn unquote_yaml(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

fn scan_rule_blocks(text: &str) -> Vec<RuleBlock> {
    static CAP_RE: OnceLock<Regex> = OnceLock::new();
    static EFFECT_RE: OnceLock<Regex> = OnceLock::new();
    static MATCH_RE: OnceLock<Regex> = OnceLock::new();
    static SUBKEY_RE: OnceLock<Regex> = OnceLock::new();

    let cap_re = CAP_RE.get_or_init(|| Regex::new(r"^(\s*)-\s+capability\s*:\s*(.+)$").unwrap());
    let effect_re = EFFECT_RE.get_or_init(|| Regex::new(r"^\s*effect\s*:\s*(.*)$").unwrap());
    let match_re = MATCH_RE.get_or_init(|| Regex::new(r"^\s*match\s*:\s*(.*)$").unwrap());
    let subkey_re =
        SUBKEY_RE.get_or_init(|| Regex::new(r"^\s*(effect|match|exclude)\s*:").unwrap());

    let mut blocks = Vec::new();
    let mut current: Option<RuleBlock> = None;
    let mut item_indent = 0usize;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(cap) = cap_re.captures(line) {
            if let Some(prev) = current.take() {
                blocks.push(prev);
            }
            item_indent = cap[1].len();
            current = Some(RuleBlock {
                capability: unquote_yaml(&cap[2]),
                effect: String::new(),
                has_match: false,
            });
            continue;
        }
        let Some(ref mut cur) = current else {
            continue;
        };

        let indent = line.bytes().take_while(|b| b.is_ascii_whitespace()).count();
        if indent <= item_indent && !subkey_re.is_match(line) {
            blocks.push(current.take().unwrap());
            continue;
        }

        if let Some(cap) = effect_re.captures(line) {
            cur.effect = unquote_yaml(&cap[1]);
            continue;
        }
        if let Some(cap) = match_re.captures(line) {
            let inline = unquote_yaml(&cap[1]);
            cur.has_match = if inline.is_empty() {
                true
            } else {
                inline != "[]"
            };
        }
    }
    if let Some(prev) = current {
        blocks.push(prev);
    }
    blocks
}

fn has_all_managed_unconditional_allow(text: &str) -> bool {
    let blocks = scan_rule_blocks(text);
    MANAGED_CAPABILITIES.iter().all(|&cap| {
        blocks
            .iter()
            .any(|rule| rule.capability == cap && rule.effect == "allow" && !rule.has_match)
    })
}

fn find_managed_denies(text: &str) -> Vec<String> {
    let managed: HashSet<&str> = MANAGED_CAPABILITIES.iter().copied().collect();
    let mut denied = Vec::new();
    for rule in scan_rule_blocks(text) {
        if rule.effect == "deny"
            && managed.contains(rule.capability.as_str())
            && !denied.contains(&rule.capability)
        {
            denied.push(rule.capability);
        }
    }
    denied
}

fn yaml_blocked_reason(yaml_text: Option<&str>, json_text: Option<&str>) -> Option<String> {
    let yaml_empty = yaml_text.map(|s| s.trim().is_empty()).unwrap_or(true);
    if yaml_empty && json_text.map(|s| !s.trim().is_empty()).unwrap_or(false) {
        return Some("当前生效的是 permissions.json；YAML 一旦创建会覆盖它的优先级，请先手动把规则迁移到 permissions.yaml".to_string());
    }
    static RULES_RE: OnceLock<Regex> = OnceLock::new();
    let rules_re = RULES_RE.get_or_init(|| Regex::new(r"(?m)^\s*rules\s*:").unwrap());
    if !yaml_empty && !rules_re.is_match(yaml_text.unwrap_or("")) {
        return Some("permissions.yaml 缺少 rules 顶层键，格式无法识别，已跳过自动修改".to_string());
    }
    None
}

struct YamlState {
    path: PathBuf,
    text: String,
    file_exists: bool,
    managed: bool,
    unconditional_allow: bool,
    denied_caps: Vec<String>,
    blocked_reason: Option<String>,
}

async fn read_yaml_state() -> YamlState {
    let file = permissions_yaml_path();
    let yaml_text = read_text_if_exists(&file).await.ok().flatten();
    let json_text = read_text_if_exists(&permissions_json_path())
        .await
        .ok()
        .flatten();
    let text = yaml_text.clone().unwrap_or_default();
    let blocked_reason = yaml_blocked_reason(yaml_text.as_deref(), json_text.as_deref());
    YamlState {
        path: file,
        file_exists: yaml_text.is_some(),
        managed: text.contains(BEGIN_MARK),
        unconditional_allow: has_all_managed_unconditional_allow(&text),
        denied_caps: find_managed_denies(&text),
        text,
        blocked_reason,
    }
}

fn yaml_target(state: &YamlState) -> ShellAutoApproveTarget {
    let note = state.blocked_reason.clone().or_else(|| {
        if state.managed && !state.denied_caps.is_empty() {
            Some(format!(
                "同一份配置里存在 {} 的 deny 规则，它的优先级高于放行",
                state.denied_caps.join("、")
            ))
        } else {
            None
        }
    });
    ShellAutoApproveTarget {
        kind: "permissionsYaml".to_string(),
        label: "Kiro Agent 权限规则：permissions.yaml".to_string(),
        path: state.path.to_string_lossy().into_owned(),
        file_exists: state.file_exists,
        applied: state.managed,
        writable: state.blocked_reason.is_none(),
        note,
    }
}

async fn apply_yaml_block(state: &YamlState) -> Result<ShellApproveYamlBackup, String> {
    let backup = ShellApproveYamlBackup {
        existed: state.file_exists,
        content: state.text.clone(),
    };
    let base = if state.text.trim().is_empty() {
        "rules:\n".to_string()
    } else {
        format!("{}\n", state.text.trim_end())
    };
    let next = format!("{base}{}\n", managed_block());
    write_file_atomic(&state.path, next.as_bytes(), Some(0o644))
        .await
        .map_err(|e| e.to_string())?;
    Ok(backup)
}

async fn restore_yaml(backup: Option<&ShellApproveYamlBackup>) -> Result<(), String> {
    let file = permissions_yaml_path();
    if let Some(b) = backup {
        if b.existed {
            write_file_atomic(&file, b.content.as_bytes(), Some(0o644))
                .await
                .map_err(|e| e.to_string())?;
        } else {
            let _ = tokio::fs::remove_file(&file).await;
        }
        return Ok(());
    }

    let Some(current) = read_text_if_exists(&file).await.ok().flatten() else {
        return Ok(());
    };
    if !current.contains(BEGIN_MARK) {
        return Ok(());
    }
    let stripped = strip_managed_block(&current);
    static MULTI_NL: OnceLock<Regex> = OnceLock::new();
    let multi_nl = MULTI_NL.get_or_init(|| Regex::new(r"\n{3,}").unwrap());
    let collapsed = format!(
        "{}\n",
        multi_nl.replace_all(&stripped, "\n\n").trim_end()
    );
    static EMPTY_RULES: OnceLock<Regex> = OnceLock::new();
    let empty_rules = EMPTY_RULES.get_or_init(|| Regex::new(r"^\s*rules\s*:\s*$").unwrap());
    if empty_rules.is_match(collapsed.trim()) {
        let _ = tokio::fs::remove_file(&file).await;
    } else {
        write_file_atomic(&file, collapsed.as_bytes(), Some(0o644))
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn build_status(trusted: &TrustedState, yaml: &YamlState) -> ShellAutoApproveStatus {
    let targets = vec![trusted_target(trusted), yaml_target(yaml)];
    let writable: Vec<&ShellAutoApproveTarget> = targets.iter().filter(|t| t.writable).collect();
    let applied: Vec<&ShellAutoApproveTarget> =
        writable.iter().copied().filter(|t| t.applied).collect();

    let mut deny_reasons = Vec::new();
    if !trusted.denylist.is_empty() {
        let preview: Vec<&str> = trusted.denylist.iter().take(3).map(String::as_str).collect();
        let suffix = if trusted.denylist.len() > 3 { "…" } else { "" };
        deny_reasons.push(format!(
            "kiroAgent.commandDenylist 中有 {} 项拒绝规则（{}{suffix}）",
            trusted.denylist.len(),
            preview.join("、")
        ));
    }
    if !yaml.denied_caps.is_empty() {
        deny_reasons.push(format!(
            "permissions.yaml 中存在 {} 的 deny 规则",
            yaml.denied_caps.join("、")
        ));
    }

    let blocked_reason = if writable.is_empty() {
        let notes: Vec<&str> = targets.iter().filter_map(|t| t.note.as_deref()).collect();
        Some(if notes.is_empty() {
            "没有可写入的 Kiro 配置".to_string()
        } else {
            notes.join("；")
        })
    } else {
        None
    };

    ShellAutoApproveStatus {
        enabled: !writable.is_empty() && applied.len() == writable.len(),
        partial: !applied.is_empty() && applied.len() < writable.len(),
        requires_restart: false,
        has_backup: get_shell_approve_backup().is_some(),
        external_allow: applied.is_empty() && yaml.unconditional_allow,
        deny_conflict: !applied.is_empty() && !deny_reasons.is_empty(),
        deny_conflict_reason: if deny_reasons.is_empty() {
            None
        } else {
            Some(deny_reasons.join("；"))
        },
        blocked_reason,
        targets,
    }
}

pub async fn get_shell_auto_approve_status() -> ShellAutoApproveStatus {
    let (trusted, yaml) = tokio::join!(read_trusted_state(), read_yaml_state());
    build_status(&trusted, &yaml)
}

pub async fn enable_shell_auto_approve() -> Result<ShellAutoApproveStatus, String> {
    let (trusted, yaml) = tokio::join!(read_trusted_state(), read_yaml_state());
    let previous = get_shell_approve_backup();

    let settings_backup = previous.as_ref().and_then(|p| p.settings.clone());
    let yaml_backup = previous.as_ref().and_then(|p| p.yaml.clone());
    let mut failures = Vec::new();
    let mut next_settings = settings_backup.clone();
    let mut next_yaml = yaml_backup.clone();
    let mut wrote = false;

    if trusted.installed {
        if !trusted_target(&trusted).applied {
            match apply_trusted_wildcard().await {
                Ok(fresh) => {
                    if next_settings.is_none() {
                        next_settings = Some(fresh);
                    }
                    wrote = true;
                }
                Err(e) => failures.push(format!("写入 Kiro 设置失败：{e}")),
            }
        }
    } else if let Some(note) = trusted_target(&trusted).note {
        failures.push(note);
    }

    if let Some(ref reason) = yaml.blocked_reason {
        failures.push(reason.clone());
    } else if !yaml.managed {
        match apply_yaml_block(&yaml).await {
            Ok(fresh) => {
                if next_yaml.is_none() {
                    next_yaml = Some(fresh);
                }
                wrote = true;
            }
            Err(e) => failures.push(format!("写入 permissions.yaml 失败：{e}")),
        }
    }

    let status = get_shell_auto_approve_status().await;
    if !status.targets.iter().any(|t| t.applied) {
        return Err(failures
            .into_iter()
            .next()
            .unwrap_or_else(|| "未能写入任何 Kiro 配置".to_string()));
    }
    if wrote || previous.is_none() {
        set_shell_approve_backup(Some(ShellApproveBackup {
            saved_at: previous.map(|p| p.saved_at).unwrap_or_else(now_ms),
            yaml: next_yaml,
            settings: next_settings,
        }));
    }

    log(
        if failures.is_empty() { "info" } else { "warn" },
        &format!(
            "[KiroPermissions] 已开启自动同意 shell 命令{}",
            if failures.is_empty() {
                String::new()
            } else {
                format!("（部分项跳过：{}）", failures.join("；"))
            }
        ),
    );
    Ok(get_shell_auto_approve_status().await)
}

pub async fn disable_shell_auto_approve() -> Result<ShellAutoApproveStatus, String> {
    let backup = get_shell_approve_backup();
    restore_trusted(backup.as_ref().and_then(|b| b.settings.as_ref())).await?;
    restore_yaml(backup.as_ref().and_then(|b| b.yaml.as_ref())).await?;
    set_shell_approve_backup(None);
    log(
        "info",
        if backup.is_some() {
            "[KiroPermissions] 已关闭自动同意 shell 命令，并还原开启前的配置"
        } else {
            "[KiroPermissions] 已关闭自动同意 shell 命令（无备份，已移除本应用写入的放行项）"
        },
    );
    Ok(get_shell_auto_approve_status().await)
}

pub fn shell_approve_target_path(kind: &str) -> PathBuf {
    if kind == "permissionsYaml" {
        permissions_yaml_path()
    } else {
        kiro_settings_path()
    }
}
