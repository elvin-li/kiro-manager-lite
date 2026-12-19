// 一键写入桌面 / 命令行 agent 的配置，让它们把请求打到本地反代
//
// 写之前把原文件整份存进本应用的 store，「还原」时原样写回或按段摘除；
// 原本不存在的文件在还原时删除，不留下空壳配置。

pub mod chinese_ides;
pub mod claude;
pub mod codex;
pub mod cursor;
pub mod deepseek;
pub mod install;
pub mod vscode;

pub use codex::{build_codex_catalog, read_codex_template, sync_codex_catalog_file};

use crate::logging::log;
use crate::store::{
    get_proxy_client_backup, get_proxy_client_connection, relay_client_key,
    set_proxy_client_backup, set_proxy_client_connection, ProxyClientBackup,
    ProxyClientBackupFile,
};
use crate::types::{
    KiroModelInfo, ModelEffort, ProxyClientConnection, ProxyClientState, RelayCloseResult,
    RelayProvider,
};
use crate::util_child_env::{apply_clean_env, apply_clean_env_tokio};
use crate::utils::{now_ms, read_text_if_exists, write_file_atomic};
use base64::Engine as _;
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

pub(crate) const FALLBACK_INPUT_TOKENS: u64 = 200_000;
pub(crate) const FALLBACK_OUTPUT_TOKENS: u64 = 64_000;
pub(crate) const CLIENT_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

pub const CLIENT_TARGETS: &[&str] = &[
    "claudeCode",
    "codex",
    "claudeApp",
    "codexApp",
    "cursor",
    "deepseek",
    "deepseekApp",
    "kiroIde",
    "vscode",
    "workbuddy",
    "qoder",
    "zcode",
    "kimi",
];

const TARGETS: &[&str] = CLIENT_TARGETS;

pub fn target_protocols(target: &str) -> &'static [&'static str] {
    match target {
        "claudeCode" | "claudeApp" | "zcode" => &["anthropic"],
        "codex" | "codexApp" => &["responses"],
        "kiroIde" => &["anthropic", "responses", "openai"],
        "vscode" | "workbuddy" | "deepseek" | "deepseekApp" => &["openai"],
        "qoder" => &["anthropic", "openai"],
        "kimi" => &["anthropic", "responses", "openai"],
        "cursor" => &["openai", "anthropic", "responses"],
        _ => &[],
    }
}

pub fn pick_relay_protocol(target: &str, provider: &RelayProvider) -> Option<&'static str> {
    let supported = target_protocols(target);
    for &proto in supported {
        if provider
            .protocols
            .iter()
            .any(|p| p.eq_ignore_ascii_case(proto))
        {
            return Some(proto);
        }
    }
    None
}

fn kiro_ide_settings_path() -> PathBuf {
    if cfg!(target_os = "windows") {
        let roaming = std::env::var("APPDATA")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData").join("Roaming"));
        return roaming.join("Kiro").join("User").join("settings.json");
    }
    if cfg!(target_os = "macos") {
        return home_dir()
            .join("Library")
            .join("Application Support")
            .join("Kiro")
            .join("User")
            .join("settings.json");
    }
    let config_home = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    config_home.join("Kiro").join("User").join("settings.json")
}

fn kiro_ide_files() -> Vec<String> {
    vec![kiro_ide_settings_path().to_string_lossy().into_owned()]
}

pub fn get_client_connection_map() -> HashMap<String, ProxyClientConnection> {
    let mut map = HashMap::new();
    for &target in TARGETS {
        if let Some(conn) = get_proxy_client_connection(target) {
            map.insert(target.to_string(), conn);
        }
    }
    map
}

fn relay_apply_info(target: &str, provider: &RelayProvider, relay_port: u16) -> Result<ClientApplyInfo, String> {
    if provider.models.is_empty() {
        return Err(format!("供应商「{}」还没有配置模型", provider.name));
    }
    let models: Vec<KiroModelInfo> = provider
        .models
        .iter()
        .map(|m| {
            let input_types = match m.images {
                Some(true) => Some(vec!["TEXT".to_string(), "IMAGE".to_string()]),
                Some(false) => Some(vec!["TEXT".to_string()]),
                None => None,
            };
            let effort = m.efforts.as_ref().filter(|e| !e.is_empty()).map(|opts| {
                let default = if opts.iter().any(|o| o == "medium") {
                    Some("medium".to_string())
                } else {
                    opts.first().cloned()
                };
                ModelEffort {
                    path: Vec::new(),
                    default,
                    options: opts.clone(),
                }
            });
            KiroModelInfo {
                model_id: m.id.clone(),
                model_name: m.name.clone().or_else(|| Some(m.id.clone())),
                max_input_tokens: m.context_window,
                max_output_tokens: m.max_output_tokens,
                input_types,
                effort,
                ..Default::default()
            }
        })
        .collect();

    let model = provider
        .default_model
        .as_deref()
        .filter(|d| !d.is_empty() && models.iter().any(|m| m.model_id == *d))
        .map(str::to_string)
        .unwrap_or_else(|| models[0].model_id.clone());

    let api_key = relay_client_key(target);
    let base_url = format!("http://127.0.0.1:{relay_port}");
    Ok(ClientApplyInfo {
        base_url,
        api_key,
        model,
        effort: String::new(),
        models,
    })
}

#[derive(Debug, Clone)]
pub struct ClientApplyInfo {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub effort: String,
    pub models: Vec<KiroModelInfo>,
}

// ============ 通用辅助 ============

pub(crate) fn home_dir() -> PathBuf {
    install::home_dir()
}

pub(crate) fn eol_of(content: &str) -> &'static str {
    if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

pub(crate) fn model_input_tokens(m: &KiroModelInfo) -> u64 {
    m.max_input_tokens
        .filter(|&v| v > 0)
        .unwrap_or(FALLBACK_INPUT_TOKENS)
}

pub(crate) fn model_output_tokens(m: &KiroModelInfo) -> u64 {
    m.max_output_tokens
        .filter(|&v| v > 0)
        .unwrap_or(FALLBACK_OUTPUT_TOKENS)
}

pub(crate) fn ordered_models(info: &ClientApplyInfo) -> Vec<KiroModelInfo> {
    let list: Vec<KiroModelInfo> = if info.models.is_empty() {
        vec![KiroModelInfo {
            model_id: info.model.clone(),
            ..Default::default()
        }]
    } else {
        info.models.clone()
    };
    let auto: Vec<KiroModelInfo> = list
        .iter()
        .filter(|m| m.model_id == "auto")
        .cloned()
        .collect();
    let real: Vec<KiroModelInfo> = list
        .iter()
        .filter(|m| m.model_id != "auto")
        .cloned()
        .collect();

    let mut ordered = Vec::with_capacity(list.len());
    ordered.extend(real.iter().filter(|m| m.model_id == info.model).cloned());
    ordered.extend(real.iter().filter(|m| m.model_id != info.model).cloned());

    if auto.is_empty() {
        return ordered;
    }
    if info.model == "auto" {
        let mut out = auto;
        out.extend(ordered);
        return out;
    }
    let mut out = Vec::with_capacity(list.len());
    if let Some(first) = ordered.first().cloned() {
        out.push(first);
    }
    out.extend(auto);
    if ordered.len() > 1 {
        out.extend(ordered.into_iter().skip(1));
    }
    out
}

pub(crate) fn kiro_label(m: &KiroModelInfo) -> String {
    let raw = m
        .model_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| codex::kiro_display_name(&m.model_id));
    let name = raw.trim();
    static KIRO_PREFIX_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^kiro\b").unwrap());
    if KIRO_PREFIX_RE.is_match(name) {
        name.to_string()
    } else {
        format!("Kiro {name}")
    }
}

pub(crate) fn model_takes_images(m: &KiroModelInfo) -> bool {
    m.input_types
        .as_ref()
        .map(|types| types.iter().any(|t| t == "IMAGE"))
        .unwrap_or(true)
}

pub(crate) fn client_efforts(m: &KiroModelInfo) -> Vec<String> {
    m.effort
        .as_ref()
        .map(|e| {
            e.options
                .iter()
                .filter(|opt| CLIENT_EFFORTS.contains(&opt.as_str()))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn default_effort_of(m: &KiroModelInfo, efforts: &[String]) -> String {
    if let Some(def) = m.effort.as_ref().and_then(|e| e.default.as_ref()) {
        if efforts.iter().any(|e| e == def) {
            return def.clone();
        }
    }
    efforts
        .get(efforts.len() / 2)
        .cloned()
        .unwrap_or_default()
}

pub(crate) async fn read_json_object(file: &Path) -> Result<Map<String, Value>, String> {
    let text = read_text_if_exists(file)
        .await
        .map_err(|e| e.to_string())?;
    let Some(raw) = text.filter(|s| !s.trim().is_empty()) else {
        return Ok(Map::new());
    };
    let parsed: Value = serde_json::from_str(&raw)
        .map_err(|_| format!("{} 不是合法的 JSON，请先手动检查", file.display()))?;
    Ok(parsed.as_object().cloned().unwrap_or_default())
}

pub(crate) async fn write_json_file(
    file: &Path,
    value: &Value,
    indent: &str,
    mode600: bool,
) -> Result<(), String> {
    let mut buf = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
    value.serialize(&mut ser).map_err(|e| e.to_string())?;
    buf.push(b'\n');
    let mode = if mode600 { Some(0o600) } else { None };
    write_file_atomic(file, &buf, mode)
        .await
        .map_err(|e| e.to_string())
}

// ============ 启动命令与进程管理 ============

pub(crate) async fn require_app(target: &str) -> Result<String, String> {
    install::locate_client(target)
        .await
        .path
        .ok_or_else(|| format!("没有找到 {}", install::install_label(target)))
}

pub(crate) fn cli_invoke(target: &str, name: &str) -> String {
    let located = install::locate_cli_sync(target);
    if located.custom {
        if let Some(path) = located.path {
            return format!(r#""{path}""#);
        }
    }
    name.to_string()
}

pub(crate) fn win_spawnable(file: &str, args: &[&str]) -> (String, Vec<String>, Option<String>) {
    if cfg!(target_os = "windows") {
        let lower = file.to_ascii_lowercase();
        if lower.ends_with(".cmd") || lower.ends_with(".bat") {
            let comspec = std::env::var("ComSpec")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "cmd.exe".to_string());
            let quote = |value: &str| -> String { format!(r#""{}""#, value.replace('"', r#""""#)) };
            let joined = std::iter::once(file)
                .chain(args.iter().copied())
                .map(quote)
                .collect::<Vec<_>>()
                .join(" ");
            return (comspec, Vec::new(), Some(format!(r#"/d /s /c "{joined}""#)));
        }
    }
    (
        file.to_string(),
        args.iter().map(|s| (*s).to_string()).collect(),
        None,
    )
}

pub(crate) async fn run_cmd(command: &str, args: &[&str], timeout_ms: u64) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new(command);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    apply_clean_env_tokio(&mut cmd);
    #[cfg(windows)]
    {
        cmd.creation_flags(0x08000000);
    }
    let output = tokio::time::timeout(Duration::from_millis(timeout_ms), cmd.output())
        .await
        .map_err(|_| format!("{command} 执行超时"))?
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

fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn win_install_root(exe: &str) -> PathBuf {
    let mut dir = Path::new(exe)
        .parent()
        .unwrap_or_else(|| Path::new(exe))
        .to_path_buf();
    let base = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    if base == "app" || base.starts_with("app-") {
        if let Some(p) = dir.parent() {
            dir = p.to_path_buf();
        }
    }
    if dir
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(|s| s.to_lowercase())
        .as_deref()
        == Some(".qoder-versions")
    {
        if let Some(gp) = dir.parent().and_then(|p| p.parent()) {
            dir = gp.to_path_buf();
        }
    }
    dir
}

static WIN_PROC_CACHE: OnceLock<Mutex<Option<(Instant, Vec<String>)>>> = OnceLock::new();
const WIN_PROC_CACHE_TTL: Duration = Duration::from_secs(3);

pub(crate) fn invalidate_win_proc_cache() {
    if let Some(lock) = WIN_PROC_CACHE.get() {
        if let Ok(mut guard) = lock.try_lock() {
            *guard = None;
        }
    }
}

async fn win_process_paths() -> Vec<String> {
    let lock = WIN_PROC_CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = lock.lock().await;
    if let Some((at, paths)) = guard.as_ref() {
        if at.elapsed() < WIN_PROC_CACHE_TTL {
            return paths.clone();
        }
    }
    let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; Get-Process | Where-Object { $_.Path } | ForEach-Object { $_.Path }";
    let out = run_cmd(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", script],
        10_000,
    )
    .await
    .unwrap_or_default();
    let paths: Vec<String> = out
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    *guard = Some((Instant::now(), paths.clone()));
    paths
}

fn is_win_app_process(proc_path: &str, exe: &str) -> bool {
    let proc = proc_path.to_lowercase();
    let root = format!(
        "{}\\",
        win_install_root(exe)
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_lowercase()
    );
    let proc_base = Path::new(&proc)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let exe_base = Path::new(exe)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    proc.starts_with(&root) && proc_base == exe_base
}

async fn win_app_running(target: &str) -> bool {
    let Some(exe) = install::locate_client(target).await.path else {
        return false;
    };
    win_process_paths()
        .await
        .iter()
        .any(|p| is_win_app_process(p, &exe))
}

pub(crate) async fn app_running(target: &str, pgrep_args: &[&str]) -> bool {
    if cfg!(target_os = "windows") {
        return win_app_running(target).await;
    }
    if cfg!(target_os = "macos") {
        return run_cmd("pgrep", pgrep_args, 5_000).await.is_ok();
    }
    false
}

async fn run_powershell(script: &str, timeout_ms: u64) -> Result<String, String> {
    let utf16: Vec<u8> = script
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&utf16);
    run_cmd(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded],
        timeout_ms,
    )
    .await
}

pub(crate) async fn quit_win_app(exe: &str) -> String {
    let root = format!(
        "{}\\",
        win_install_root(exe)
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
    );
    let name = Path::new(exe)
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let script = [
        format!("$root = {}", ps_quote(&root)),
        format!(
            "$procs = @(Get-Process -Name {} -ErrorAction SilentlyContinue |",
            ps_quote(name)
        ),
        "  Where-Object { $_.Path -and $_.Path.StartsWith($root, [StringComparison]::OrdinalIgnoreCase) })".to_string(),
        "if ($procs.Count -eq 0) { 'closed'; exit }".to_string(),
        "$procs | Where-Object { $_.MainWindowHandle -ne 0 } | ForEach-Object { [void]$_.CloseMainWindow() }".to_string(),
        "for ($i = 0; $i -lt 12; $i++) {".to_string(),
        "  Start-Sleep -Milliseconds 500".to_string(),
        "  $alive = @($procs | Where-Object { -not $_.HasExited })".to_string(),
        "  if ($alive.Count -eq 0) { 'closed'; exit }".to_string(),
        "}".to_string(),
        "$alive = @($procs | Where-Object { -not $_.HasExited })".to_string(),
        "$alive | ForEach-Object { & taskkill.exe /PID $_.Id /T /F 2>&1 | Out-Null }".to_string(),
        "Start-Sleep -Milliseconds 500".to_string(),
        "$alive = @($alive | Where-Object { -not $_.HasExited })".to_string(),
        "if ($alive.Count -eq 0) { 'killed' } else { 'failed' }".to_string(),
    ]
    .join("\n");

    let out = run_powershell(&script, 20_000)
        .await
        .unwrap_or_else(|_| "failed".to_string());
    out.lines()
        .last()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "failed".to_string())
}

async fn restart_win_app(label: &str, target: &str) -> Result<(), String> {
    let exe = require_app(target).await?;
    let result = quit_win_app(&exe).await;
    if result == "failed" {
        return Err(format!(
            "{label} 没能自动退出，请手动完全退出（含托盘图标）后再打开"
        ));
    }
    if result == "killed" {
        log(
            "info",
            &format!("[Proxy] {label} 关闭窗口后仍在托盘运行，已结束其进程"),
        );
    }
    invalidate_win_proc_cache();

    let mut cmd = Command::new(&exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(dir) = Path::new(&exe).parent() {
        cmd.current_dir(dir);
    }
    apply_clean_env(&mut cmd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        cmd.creation_flags(0x00000008 | 0x00000200);
    }
    cmd.spawn()
        .map_err(|e| format!("无法启动 {label}：{e}"))?;
    log("info", &format!("[Proxy] 已重启 {label}：{exe}"));
    Ok(())
}

pub(crate) enum AppRef<'a> {
    Id(&'a str),
    Name(&'a str),
}

pub(crate) async fn restart_mac_app(
    label: &str,
    target: &str,
    app: AppRef<'_>,
    pgrep_args: &[&str],
    unsupported: Option<&str>,
    stuck: Option<&str>,
    done: Option<&str>,
) -> Result<(), String> {
    if cfg!(target_os = "windows") {
        return restart_win_app(label, target).await;
    }
    if !cfg!(target_os = "macos") {
        return Err(unsupported
            .map(str::to_string)
            .unwrap_or_else(|| format!("代为重启目前只支持 macOS 和 Windows，请手动退出 {label} 后重新打开")));
    }
    let app_path = require_app(target).await?;
    if app_running(target, pgrep_args).await {
        let script_target = match app {
            AppRef::Id(id) => format!(r#"application id "{id}""#),
            AppRef::Name(name) => format!(r#"application "{name}""#),
        };
        let _ = run_cmd(
            "osascript",
            &["-e", &format!("tell {script_target} to quit")],
            15_000,
        )
        .await;
        for _ in 0..24 {
            if !app_running(target, pgrep_args).await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        if app_running(target, pgrep_args).await {
            return Err(stuck
                .map(str::to_string)
                .unwrap_or_else(|| format!("{label} 没能自动退出，请手动退出后再打开")));
        }
    }
    run_cmd("open", &[&app_path], 15_000).await?;
    let default_done = format!("[Proxy] 已重启 {label}");
    log("info", done.unwrap_or(&default_done));
    Ok(())
}

pub(crate) async fn open_in_terminal(command: &str) -> Result<(), String> {
    if cfg!(target_os = "macos") {
        let escaped = command.replace('\\', "\\\\").replace('"', "\\\"");
        run_cmd(
            "osascript",
            &[
                "-e",
                &format!(r#"tell application "Terminal" to do script "{escaped}""#),
                "-e",
                r#"tell application "Terminal" to activate"#,
            ],
            15_000,
        )
        .await?;
        return Ok(());
    }
    if cfg!(target_os = "windows") {
        let mut cmd = Command::new("cmd");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.raw_arg(format!(r#"/c start "" cmd /k {command}"#));
            cmd.creation_flags(0x00000008 | 0x00000200);
        }
        #[cfg(not(windows))]
        {
            cmd.args(["/c", "start", "\"\"", "cmd", "/k", command]);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_clean_env(&mut cmd);
        cmd.spawn().map_err(|e| format!("无法打开终端：{e}"))?;
        return Ok(());
    }
    Err(format!("请手动在终端运行：{command}"))
}

// ============ 系统代理回环检测 ============

#[derive(Debug, Clone)]
struct SystemProxy {
    host: String,
    port: u16,
}

async fn system_proxy() -> Option<SystemProxy> {
    if cfg!(target_os = "macos") {
        let out = run_cmd("scutil", &["--proxy"], 5_000).await.ok()?;
        static ENABLE_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\bHTTPEnable\s*:\s*1\b").unwrap());
        static HOST_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\bHTTPProxy\s*:\s*(\S+)").unwrap());
        static PORT_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\bHTTPPort\s*:\s*(\d+)").unwrap());
        if !ENABLE_RE.is_match(&out) {
            return None;
        }
        let host = HOST_RE.captures(&out)?.get(1)?.as_str().to_string();
        let port: u16 = PORT_RE.captures(&out)?.get(1)?.as_str().parse().ok()?;
        if host.is_empty() || port == 0 {
            return None;
        }
        return Some(SystemProxy { host, port });
    }
    let raw = std::env::var("HTTP_PROXY")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("http_proxy").ok().filter(|s| !s.is_empty()))?;
    let parsed = url::Url::parse(&raw).ok()?;
    let host = parsed.host_str()?.to_string();
    let port = parsed.port().unwrap_or(80);
    Some(SystemProxy { host, port })
}

async fn loopback_reachable_via(proxy: &SystemProxy, base_url: &str) -> bool {
    let Ok(target) = url::Url::parse(&format!("{base_url}/health")) else {
        return false;
    };
    let Some(host) = target.host_str() else {
        return false;
    };
    let host_header = match target.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    };
    let req = format!(
        "GET {target} HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\n\r\n"
    );

    let fut = async {
        let mut stream =
            tokio::net::TcpStream::connect((proxy.host.as_str(), proxy.port)).await.ok()?;
        stream.write_all(req.as_bytes()).await.ok()?;
        let mut buf = [0u8; 256];
        let n = stream.read(&mut buf).await.ok()?;
        let head = String::from_utf8_lossy(&buf[..n]);
        let status_line = head.lines().next()?;
        let code = status_line.split_whitespace().nth(1)?;
        Some(code == "200")
    };

    tokio::time::timeout(Duration::from_secs(5), fut)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

async fn proxy_alive_direct(base_url: &str) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(1_500))
        .build()
    else {
        return false;
    };
    match client.get(format!("{base_url}/health")).send().await {
        Ok(resp) => resp.status().as_u16() == 200,
        Err(_) => false,
    }
}

static LOOPBACK_CACHE: OnceLock<Mutex<Option<(String, Instant, Option<String>)>>> = OnceLock::new();
const LOOPBACK_CACHE_TTL: Duration = Duration::from_secs(30);

async fn proxy_loopback_warning(base_url: &str) -> Option<String> {
    let proxy = system_proxy().await?;
    let key = format!("{}:{}|{}", proxy.host, proxy.port, base_url);
    let lock = LOOPBACK_CACHE.get_or_init(|| Mutex::new(None));
    {
        let guard = lock.lock().await;
        if let Some((cached_key, at, val)) = guard.as_ref() {
            if cached_key == &key && at.elapsed() < LOOPBACK_CACHE_TTL {
                return val.clone();
            }
        }
    }

    let value = if proxy_alive_direct(base_url).await
        && !loopback_reachable_via(&proxy, base_url).await
    {
        Some(format!(
            "系统代理（{}:{}）把本机请求转发到了远端，客户端会连不上反代。请在代理工具的规则里把 127.0.0.1/8 设为 DIRECT（直连）后重试。",
            proxy.host, proxy.port
        ))
    } else {
        None
    };

    let mut guard = lock.lock().await;
    *guard = Some((key, Instant::now(), value.clone()));
    value
}

// ============ 文件清单、备份与安装检测 ============

fn client_files(target: &str) -> Vec<String> {
    match target {
        "claudeCode" => claude::claude_code_files(),
        "claudeApp" => claude::claude_app_files(),
        "codex" => codex::codex_files(),
        "codexApp" => codex::codex_app_files(),
        "cursor" => cursor::cursor_files(),
        "deepseek" => deepseek::deepseek_files(),
        "deepseekApp" => deepseek::deepseek_app_files(),
        "kiroIde" => kiro_ide_files(),
        "vscode" => vscode::vscode_files(),
        "workbuddy" => chinese_ides::workbuddy_files(),
        "qoder" => chinese_ides::qoder_files(),
        "zcode" => chinese_ides::zcode_files(),
        "kimi" => chinese_ides::kimi_files(),
        _ => Vec::new(),
    }
}

pub fn display_files(target: &str) -> Vec<String> {
    match target {
        "claudeCode" => claude::claude_code_files(),
        "claudeApp" => claude::claude_app_display_files(),
        "codex" => codex::codex_display_files(),
        "codexApp" => codex::codex_app_files(),
        "cursor" => cursor::cursor_files(),
        "deepseek" => deepseek::deepseek_display_files(),
        "deepseekApp" => deepseek::deepseek_app_files(),
        "kiroIde" => kiro_ide_files(),
        "vscode" => vscode::vscode_files(),
        "workbuddy" => chinese_ides::workbuddy_files(),
        "qoder" => chinese_ides::qoder_files(),
        "zcode" => chinese_ides::zcode_files(),
        "kimi" => chinese_ides::kimi_files(),
        _ => Vec::new(),
    }
}

async fn snapshot(target: &str) -> Result<(), String> {
    let existing = get_proxy_client_backup(target);
    let recorded: HashSet<String> = existing
        .as_ref()
        .map(|b| b.files.iter().map(|f| f.path.clone()).collect())
        .unwrap_or_default();
    let mut files: Vec<ProxyClientBackupFile> = existing
        .as_ref()
        .map(|b| b.files.clone())
        .unwrap_or_default();
    let mut added = false;

    for file in client_files(target) {
        if recorded.contains(&file) {
            continue;
        }
        let content = read_text_if_exists(Path::new(&file))
            .await
            .map_err(|e| e.to_string())?;
        files.push(ProxyClientBackupFile {
            path: file,
            existed: content.is_some(),
            content: content.unwrap_or_default(),
        });
        added = true;
    }

    if existing.is_none() || added {
        let saved_at = existing.map(|b| b.saved_at).unwrap_or_else(now_ms);
        set_proxy_client_backup(target, Some(ProxyClientBackup { saved_at, files }));
    }
    Ok(())
}

fn install_hint(target: &str) -> &'static str {
    match target {
        "claudeCode" => "没有找到 claude 命令。安装：npm i -g @anthropic-ai/claude-code。",
        "codex" => "没有找到 codex 命令。安装：npm i -g @openai/codex。",
        "claudeApp" => "没有找到 Claude 桌面版，可点击上方链接快捷安装。",
        "codexApp" => "没有找到 Codex 桌面版（ChatGPT），可点击上方链接快捷安装。",
        "cursor" => "没有找到 Cursor，可点击上方链接快捷安装。",
        "kiroIde" => "没有找到 Kiro IDE，请先安装 Kiro IDE。",
        "vscode" => "没有找到 VS Code，可点击上方链接快捷安装。",
        "workbuddy" => "没有找到 WorkBuddy，可点击上方链接快捷安装。",
        "qoder" => "没有找到 Qoder CN，可点击上方链接快捷安装。",
        "zcode" => "没有找到 ZCode，可点击上方链接快捷安装。",
        "kimi" => "没有找到 Kimi Code，可点击上方链接快捷安装。",
        "deepseek" => {
            "没有找到 dsh。安装：npm i -g @deepseek-ai/dsh，或先跑一次 npx @deepseek-ai/dsh web。"
        }
        "deepseekApp" => "没有找到 DeepSeek Harness 桌面版，可点击上方链接快捷安装。",
        _ => "没有检测到客户端的安装",
    }
}

struct ClientInstall {
    installed: bool,
    hint: Option<String>,
    install_path: Option<String>,
    custom_path: bool,
}

async fn detect_install(target: &str) -> ClientInstall {
    let location = install::locate_client(target).await;
    if target == "deepseek" && location.path.is_none() && deepseek::dsh_installed() {
        return ClientInstall {
            installed: true,
            hint: None,
            install_path: None,
            custom_path: location.custom,
        };
    }
    let Some(path) = location.path else {
        return ClientInstall {
            installed: false,
            hint: Some(install_hint(target).to_string()),
            install_path: None,
            custom_path: location.custom,
        };
    };
    if target == "deepseekApp" && !deepseek::dsh_desktop_ready() {
        return ClientInstall {
            installed: false,
            hint: Some(
                "请先把 DeepSeek Harness 桌面版打开一次，让它生成 profile 目录".to_string(),
            ),
            install_path: Some(path),
            custom_path: location.custom,
        };
    }
    ClientInstall {
        installed: true,
        hint: None,
        install_path: Some(path),
        custom_path: location.custom,
    }
}

async fn ensure_client_installed(target: &str) -> Result<(), String> {
    let result = detect_install(target).await;
    if !result.installed {
        return Err(result
            .hint
            .unwrap_or_else(|| format!("没有检测到 {target} 的安装")));
    }
    Ok(())
}

// ============ 对外接口 ============

async fn target_applied(target: &str, info: &ClientApplyInfo) -> bool {
    match target {
        "claudeCode" => claude::claude_code_applied(info).await,
        "claudeApp" => claude::claude_app_applied(info).await,
        "codex" => codex::codex_applied(info).await,
        "codexApp" => codex::codex_app_applied(info).await,
        "cursor" => cursor::cursor_applied(info).await,
        "deepseek" => deepseek::deepseek_applied(info).await,
        "deepseekApp" => deepseek::deepseek_app_applied(info).await,
        "kiroIde" => crate::kiro::ide::is_ide_applied(),
        "vscode" => vscode::vscode_applied(info).await,
        "workbuddy" => chinese_ides::workbuddy_applied(info).await,
        "qoder" => chinese_ides::qoder_applied(info).await,
        "zcode" => chinese_ides::zcode_applied(info).await,
        "kimi" => chinese_ides::kimi_applied(info).await,
        _ => false,
    }
}

async fn target_running(target: &str) -> Option<bool> {
    match target {
        "claudeApp" => Some(claude::claude_app_running().await),
        "codexApp" => Some(codex::codex_app_running().await),
        "cursor" => Some(cursor::cursor_running().await),
        "deepseekApp" => Some(deepseek::deepseek_app_running().await),
        "kiroIde" => Some(app_running("kiroIde", &["-x", "Kiro"]).await),
        "vscode" => Some(vscode::vscode_running().await),
        "workbuddy" => Some(chinese_ides::workbuddy_running().await),
        "qoder" => Some(chinese_ides::qoder_running().await),
        "zcode" => Some(chinese_ides::zcode_running().await),
        "kimi" => Some(chinese_ides::kimi_running().await),
        _ => None,
    }
}

async fn target_command(target: &str) -> Option<String> {
    match target {
        "claudeCode" => Some(claude::claude_code_command()),
        "codex" => Some(codex::codex_command()),
        "deepseek" => Some(deepseek::deepseek_command().await),
        _ => None,
    }
}

async fn client_warning(target: &str, proxy_issue: Option<&str>) -> Option<String> {
    if let Some(issue) = proxy_issue {
        return Some(issue.to_string());
    }
    if target == "codex" {
        return codex::codex_warning().await;
    }
    None
}

async fn build_client_state(
    target: &str,
    info: &ClientApplyInfo,
    install: ClientInstall,
    proxy_issue: Option<&str>,
) -> ProxyClientState {
    if target == "cursor" {
        let (applied, running, warning) = tokio::join!(
            cursor::cursor_applied(info),
            cursor::cursor_running(),
            cursor::cursor_warning(install.hint, install.install_path.as_deref()),
        );
        return ProxyClientState {
            target: "cursor".to_string(),
            paths: display_files(target),
            app_running: Some(running),
            installed: install.installed,
            install_path: install.install_path,
            custom_path: Some(install.custom_path),
            applied,
            has_backup: get_proxy_client_backup(target).is_some(),
            command: None,
            warning,
        };
    }

    let (applied, app_running, command, extra_warn) = tokio::join!(
        target_applied(target, info),
        target_running(target),
        target_command(target),
        client_warning(target, proxy_issue),
    );

    ProxyClientState {
        target: target.to_string(),
        paths: display_files(target),
        app_running,
        installed: install.installed,
        install_path: install.install_path,
        custom_path: Some(install.custom_path),
        applied,
        has_backup: get_proxy_client_backup(target).is_some(),
        command,
        warning: install.hint.or(extra_warn),
    }
}

pub async fn list_proxy_clients(info: &ClientApplyInfo) -> Vec<ProxyClientState> {
    proxy_client_states(info).await
}

pub async fn proxy_client_states(info: &ClientApplyInfo) -> Vec<ProxyClientState> {
    let proxy_issue = proxy_loopback_warning(&info.base_url).await;

    let mut installs: HashMap<&str, ClientInstall> = HashMap::new();
    if cfg!(target_os = "windows") {
        for &target in TARGETS {
            installs.insert(target, detect_install(target).await);
        }
    }

    let futs = TARGETS.iter().map(|&target| {
        let pre_install = installs.remove(target);
        let proxy_ref = proxy_issue.as_deref();
        async move {
            let install = match pre_install {
                Some(i) => i,
                None => detect_install(target).await,
            };
            build_client_state(target, info, install, proxy_ref).await
        }
    });

    futures_util::future::join_all(futs).await
}

pub async fn apply_proxy_client(
    target: &str,
    info: &ClientApplyInfo,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<Vec<ProxyClientState>, String> {
    if info.api_key.trim().is_empty() {
        return Err("请先设置反代的 API Key，再写入客户端配置".to_string());
    }
    if !TARGETS.contains(&target) {
        return Err(format!("未知的客户端目标：{target}"));
    }

    if target == "kiroIde" {
        crate::kiro::ide::apply_ide("local", false)?;
        set_proxy_client_connection(target, Some(ProxyClientConnection::Local));
        log("info", "[Proxy] 已将 Kiro IDE 接入本地反代");
        return Ok(proxy_client_states(info).await);
    }

    ensure_client_installed(target).await?;

    if target == "codexApp" {
        codex::quit_codex_app().await?;
    }

    snapshot(target).await?;

    match target {
        "claudeCode" => claude::apply_claude_code(info).await?,
        "claudeApp" => claude::apply_claude_app(info).await?,
        "codexApp" => codex::apply_codex_app(info).await?,
        "codex" => codex::apply_codex(info).await?,
        "deepseek" => deepseek::apply_deepseek(info).await?,
        "deepseekApp" => deepseek::apply_deepseek_app(info).await?,
        "vscode" => vscode::apply_vscode(info).await?,
        "workbuddy" => chinese_ides::apply_workbuddy(info).await?,
        "qoder" => chinese_ides::apply_qoder(info).await?,
        "zcode" => chinese_ides::apply_zcode(info).await?,
        "kimi" => chinese_ides::apply_kimi(info).await?,
        "cursor" => cursor::apply_cursor(info, progress).await?,
        _ => return Err(format!("未知的客户端目标：{target}")),
    }

    set_proxy_client_connection(target, Some(ProxyClientConnection::Local));

    log(
        "info",
        &format!(
            "[Proxy] 已写入 {target} 配置：{}",
            client_files(target).join("、")
        ),
    );

    Ok(proxy_client_states(info).await)
}

async fn restore_client_files_inner(
    target: &str,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<(), String> {
    if target == "kiroIde" {
        crate::kiro::ide::restore_ide()?;
        set_proxy_client_backup(target, None);
        set_proxy_client_connection(target, None);
        log("info", "[Proxy] 已还原 Kiro IDE 配置");
        return Ok(());
    }

    let backup = get_proxy_client_backup(target)
        .ok_or_else(|| "没有备份，无法还原".to_string())?;

    if target == "cursor" {
        cursor::restore_cursor(&backup.files, progress).await?;
        set_proxy_client_backup(target, None);
        set_proxy_client_connection(target, None);
        log("info", "[Proxy] 已还原 cursor 写入前的配置");
        return Ok(());
    }

    if target == "codexApp" {
        codex::quit_codex_app().await?;
    }

    let codex_cfg = codex::codex_config_path().to_string_lossy().into_owned();
    let codex_cat = codex::codex_catalog_path().to_string_lossy().into_owned();
    let vscode_path = vscode::vscode_models_path().to_string_lossy().into_owned();
    let qoder_path = chinese_ides::qoder_settings_path().to_string_lossy().into_owned();
    let zcode_path = chinese_ides::zcode_config_path().to_string_lossy().into_owned();
    let kimi_path = chinese_ides::kimi_config_path().to_string_lossy().into_owned();
    let wb_path = chinese_ides::workbuddy_models_path().to_string_lossy().into_owned();

    for file in backup.files {
        if target == "codexApp" && file.path == codex_cfg {
            codex::restore_codex_app().await?;
            continue;
        }
        if target == "vscode" && file.path == vscode_path {
            vscode::restore_vscode(file.existed).await?;
            continue;
        }
        if target == "qoder" && file.path == qoder_path {
            chinese_ides::restore_qoder().await?;
            continue;
        }
        if target == "zcode" && file.path == zcode_path {
            chinese_ides::restore_zcode().await?;
            continue;
        }
        if target == "kimi" && file.path == kimi_path {
            let orig = if file.existed {
                Some(file.content.as_str())
            } else {
                None
            };
            chinese_ides::restore_kimi(orig).await?;
            continue;
        }
        if target == "workbuddy" && file.path == wb_path {
            chinese_ides::restore_workbuddy(&file).await?;
            continue;
        }
        if file.path == codex_cat {
            let other = if target == "codexApp" {
                "codex"
            } else {
                "codexApp"
            };
            if get_proxy_client_backup(other).is_some() {
                continue;
            }
        }
        if file.existed {
            write_file_atomic(Path::new(&file.path), file.content.as_bytes(), None)
                .await
                .map_err(|e| e.to_string())?;
        } else if let Err(e) = tokio::fs::remove_file(&file.path).await {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(e.to_string());
            }
        }
    }

    if target == "deepseek" || target == "deepseekApp" {
        deepseek::release_dsh_search_key(target).await?;
    }
    set_proxy_client_backup(target, None);
    set_proxy_client_connection(target, None);
    log("info", &format!("[Proxy] 已还原 {target} 写入前的配置"));
    Ok(())
}

pub async fn restore_proxy_client(
    target: &str,
    info: &ClientApplyInfo,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<Vec<ProxyClientState>, String> {
    restore_client_files_inner(target, progress).await?;
    Ok(proxy_client_states(info).await)
}

/// 将指定客户端接入 API 中转（mode = "relay"），并记录所有权为 `ProxyClientConnection::Relay`。
pub async fn apply_relay_client(
    target: &str,
    provider: &RelayProvider,
    relay_port: u16,
) -> Result<ClientApplyInfo, String> {
    if !TARGETS.contains(&target) {
        return Err(format!("未知的客户端目标：{target}"));
    }
    let protocol = pick_relay_protocol(target, provider).ok_or_else(|| {
        format!(
            "供应商「{}」不支持 {} 所需的协议（{}）",
            provider.name,
            install::install_label(target),
            target_protocols(target).join(" / ")
        )
    })?;
    let info = relay_apply_info(target, provider, relay_port)?;

    if target == "kiroIde" {
        crate::kiro::ide::apply_ide("relay", false)?;
        set_proxy_client_connection(
            target,
            Some(ProxyClientConnection::Relay {
                provider_id: provider.id.clone(),
            }),
        );
        log(
            "info",
            &format!("[Relay] 已将 Kiro IDE 接到供应商「{}」", provider.name),
        );
        return Ok(info);
    }

    ensure_client_installed(target).await?;
    if target == "codexApp" {
        codex::quit_codex_app().await?;
    }
    snapshot(target).await?;

    let noop = |_line: &str| {};
    match target {
        "claudeCode" => claude::apply_claude_code(&info).await?,
        "claudeApp" => claude::apply_claude_app(&info).await?,
        "codexApp" => codex::apply_codex_app(&info).await?,
        "codex" => codex::apply_codex(&info).await?,
        "deepseek" => deepseek::apply_deepseek(&info).await?,
        "deepseekApp" => deepseek::apply_deepseek_app(&info).await?,
        "vscode" => vscode::apply_vscode(&info).await?,
        "workbuddy" => chinese_ides::apply_workbuddy(&info).await?,
        "qoder" => chinese_ides::apply_qoder(&info).await?,
        "zcode" => chinese_ides::apply_zcode(&info).await?,
        "kimi" => chinese_ides::apply_kimi(&info).await?,
        "cursor" => {
            cursor::apply_cursor_with(&info, Some(protocol), Some(&provider.name), &noop).await?
        }
        _ => return Err(format!("未知的客户端目标：{target}")),
    }

    set_proxy_client_connection(
        target,
        Some(ProxyClientConnection::Relay {
            provider_id: provider.id.clone(),
        }),
    );
    if target == "deepseek" || target == "deepseekApp" {
        let _ = deepseek::release_dsh_search_key(target).await;
    }
    log(
        "info",
        &format!(
            "[Relay] 已把 {target} 接到 {}：{}",
            provider.name,
            client_files(target).join("、")
        ),
    );
    Ok(info)
}

/// 还原指定 API 中转客户端，返回空/占位 `ClientApplyInfo` 供调用方刷新状态。
pub async fn restore_relay_client(target: &str) -> Result<ClientApplyInfo, String> {
    let noop = |_line: &str| {};
    restore_client_files_inner(target, &noop).await?;
    let relay_cfg = crate::store::get_relay_server_config();
    Ok(ClientApplyInfo {
        base_url: format!("http://127.0.0.1:{}", relay_cfg.port),
        api_key: String::new(),
        model: String::new(),
        effort: String::new(),
        models: Vec::new(),
    })
}

/// 关闭 API 中转时还原所有归属于 `ProxyClientConnection::Relay` 的客户端。
pub async fn close_relay_and_restore_all() -> RelayCloseResult {
    let mut restored = Vec::new();
    let mut failures = Vec::new();
    let noop = |_line: &str| {};

    for &target in TARGETS {
        if !matches!(
            get_proxy_client_connection(target),
            Some(ProxyClientConnection::Relay { .. })
        ) {
            continue;
        }
        match restore_client_files_inner(target, &noop).await {
            Ok(()) => restored.push(target.to_string()),
            Err(err) => failures.push(format!("{} · {err}", install::install_label(target))),
        }
    }

    RelayCloseResult { restored, failures }
}

pub async fn open_proxy_client(target: &str) -> Result<(), String> {
    match target {
        "claudeApp" => claude::open_claude_app().await,
        "codexApp" => codex::launch_codex_app().await,
        "cursor" => cursor::open_cursor().await,
        "deepseekApp" => deepseek::open_deepseek_app().await,
        "kiroIde" => {
            restart_mac_app(
                "Kiro IDE",
                "kiroIde",
                AppRef::Name("Kiro"),
                &["-x", "Kiro"],
                Some("代为重启目前只支持 macOS 和 Windows，请手动退出 Kiro IDE 后重新打开"),
                Some("Kiro IDE 没能自动退出，请手动退出后再打开"),
                None,
            )
            .await
        }
        "vscode" => vscode::open_vscode().await,
        "workbuddy" => chinese_ides::open_workbuddy().await,
        "qoder" => chinese_ides::open_qoder().await,
        "zcode" => chinese_ides::open_zcode().await,
        "kimi" => chinese_ides::open_kimi().await,
        "claudeCode" => claude::open_claude_code().await,
        "codex" => codex::open_codex().await,
        "deepseek" => deepseek::open_deepseek().await,
        _ => Err("这个客户端不支持代为启动".to_string()),
    }
}
