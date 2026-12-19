//! 使用随包内置的 Cursor++ 离线安装器（`resources/ccursor/dist/cli.cjs`）和本机 Node.js 安装补丁。
//! 仅管理 `providers.json` 中 `id == "kiro-proxy"` 的条目，保留用户自己添加的其它供应商。

use super::install::{find_binary, locate_client};
use super::{
    app_running, home_dir, kiro_label, model_input_tokens, model_output_tokens, ordered_models,
    read_json_object, restart_mac_app, write_json_file, AppRef, ClientApplyInfo,
};
use crate::events::{emit, AppEvent};
use crate::logging::log;
use crate::store::ProxyClientBackupFile;
use crate::types::KiroModelInfo;
use crate::util_child_env::apply_clean_env_tokio;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};

const CCURSOR_PROVIDER_ID: &str = "kiro-proxy";
const CURSOR_BUNDLE_ID: &str = "com.todesktop.230313mzl4w4u92";
const HTTP2_KEY: &str = "cursor.general.disableHttp2";
const INSTALL_TIMEOUT_SECS: u64 = 180;

fn ccursor_dir() -> PathBuf {
    home_dir().join(".ccursor")
}

pub(crate) fn ccursor_providers_path() -> PathBuf {
    ccursor_dir().join("providers.json")
}

fn ccursor_routes_path() -> PathBuf {
    ccursor_dir().join("routes.json")
}

pub(crate) fn cursor_settings_path() -> PathBuf {
    if cfg!(target_os = "windows") {
        let roaming = std::env::var("APPDATA")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData").join("Roaming"));
        return roaming.join("Cursor").join("User").join("settings.json");
    }
    if cfg!(target_os = "macos") {
        return home_dir()
            .join("Library")
            .join("Application Support")
            .join("Cursor")
            .join("User")
            .join("settings.json");
    }
    let config_home = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    config_home.join("Cursor").join("User").join("settings.json")
}

pub(crate) fn cursor_files() -> Vec<String> {
    vec![
        ccursor_providers_path().to_string_lossy().into_owned(),
        cursor_settings_path().to_string_lossy().into_owned(),
    ]
}

fn cursor_app_root(install_path: &str) -> PathBuf {
    if cfg!(target_os = "macos") {
        Path::new(install_path)
            .join("Contents")
            .join("Resources")
            .join("app")
    } else {
        let resolved = std::fs::canonicalize(install_path)
            .unwrap_or_else(|_| PathBuf::from(install_path));
        let mut dir = resolved
            .parent()
            .unwrap_or_else(|| Path::new(install_path))
            .to_path_buf();
        if cfg!(target_os = "linux")
            && dir.file_name().and_then(|n| n.to_str()) == Some("bin")
        {
            if let Some(p) = dir.parent() {
                dir = p.to_path_buf();
            }
        }
        dir.join("resources").join("app")
    }
}

/// 扩展已装入 Cursor 的标志：`extensions/cursor2plus/package.json` 存在。
fn is_patched_root(app_root: &Path) -> bool {
    app_root
        .join("extensions")
        .join("cursor2plus")
        .join("package.json")
        .exists()
}

pub(crate) async fn cursor_patched(install_path: Option<&str>) -> bool {
    let Some(install) = install_path else {
        return false;
    };
    is_patched_root(&cursor_app_root(install))
}

/// 定位随包内置的 `ccursor/dist/cli.cjs`：
/// 1. `<exe_dir>/../Resources/ccursor/dist/cli.cjs`（macOS `.app` 包内）
/// 2. `./resources/ccursor/dist/cli.cjs`
/// 3. `CARGO_MANIFEST_DIR/resources/ccursor/dist/cli.cjs`（开发期存在时兜底）
pub fn find_ccursor_cli() -> Result<PathBuf, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push(
                exe_dir
                    .join("..")
                    .join("Resources")
                    .join("ccursor")
                    .join("dist")
                    .join("cli.cjs"),
            );
            candidates.push(
                exe_dir
                    .join("resources")
                    .join("ccursor")
                    .join("dist")
                    .join("cli.cjs"),
            );
        }
    }
    candidates.push(PathBuf::from("resources/ccursor/dist/cli.cjs"));
    let manifest_candidate =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/ccursor/dist/cli.cjs");
    candidates.push(manifest_candidate);

    for path in &candidates {
        if path.is_file() {
            return Ok(std::fs::canonicalize(path).unwrap_or_else(|_| path.clone()));
        }
    }
    Err("未找到随包内置的 Cursor++ 离线安装器（resources/ccursor/dist/cli.cjs）".to_string())
}

fn parse_node_version_dir(name: &str) -> (u64, u64, u64) {
    let trimmed = name.trim_start_matches(['v', 'V']);
    let mut parts = trimmed.split('.').map(|s| s.parse::<u64>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn newest_versioned_node(base: &Path, sub: &[&str]) -> Option<PathBuf> {
    let rd = std::fs::read_dir(base).ok()?;
    let mut versions: Vec<((u64, u64, u64), PathBuf)> = Vec::new();
    let bin_name = if cfg!(target_os = "windows") {
        "node.exe"
    } else {
        "node"
    };
    for entry in rd.flatten() {
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let mut p = entry.path();
        for seg in sub {
            p = p.join(seg);
        }
        p = p.join(bin_name);
        if p.is_file() {
            versions.push((parse_node_version_dir(&dir_name), p));
        }
    }
    versions.sort_by(|a, b| b.0.cmp(&a.0));
    versions.into_iter().next().map(|(_, p)| p)
}

/// 定位本机 `node` 可执行文件：`PATH` / `which node`，以及 Homebrew / `/usr/local` / Volta / nvm / fnm。
pub fn find_node_binary() -> Option<PathBuf> {
    if let Some(found) = find_binary("node", &[]) {
        let p = PathBuf::from(&found);
        if p.is_file() {
            return Some(p);
        }
    }

    let home = home_dir();
    let fixed_candidates = [
        PathBuf::from("/opt/homebrew/bin/node"),
        PathBuf::from("/usr/local/bin/node"),
        home.join(".volta").join("bin").join("node"),
    ];
    for p in fixed_candidates {
        if p.is_file() {
            return Some(p);
        }
    }

    if let Some(nvm) = newest_versioned_node(&home.join(".nvm/versions/node"), &["bin"]) {
        return Some(nvm);
    }
    if let Some(fnm) =
        newest_versioned_node(&home.join(".fnm/node-versions"), &["installation", "bin"])
    {
        return Some(fnm);
    }

    None
}

fn emit_progress(line: &str, progress: &(dyn Fn(&str) + Send + Sync)) {
    progress(line);
    emit(AppEvent::ProxyClientProgress {
        target: "cursor".to_string(),
        line: line.to_string(),
    });
}

async fn pump_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    progress: &(dyn Fn(&str) + Send + Sync),
) {
    static ANSI_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*m").unwrap());
    let mut buf = [0u8; 4096];
    let mut carry = String::new();
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let chunk = String::from_utf8_lossy(&buf[..n]);
                carry.push_str(&chunk);
                while let Some(pos) = carry.find('\n') {
                    let line = carry[..pos].trim_end_matches('\r').to_string();
                    carry.drain(..=pos);
                    let clean = ANSI_RE.replace_all(&line, "");
                    let text = clean.trim();
                    if !text.is_empty() {
                        emit_progress(text, progress);
                    }
                }
            }
        }
    }
    let rest = ANSI_RE.replace_all(&carry, "");
    let text = rest.trim();
    if !text.is_empty() {
        emit_progress(text, progress);
    }
}

async fn run_offline_installer(
    app_root: &Path,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<(), String> {
    let cli = find_ccursor_cli()?;
    let node = find_node_binary().ok_or_else(|| {
        "没有找到 Node.js，请先安装 Node.js 18 以上版本（https://nodejs.org）后再接入 Cursor"
            .to_string()
    })?;

    let node_dir = node.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let existing_path = std::env::var_os("PATH").unwrap_or_default();
    let mut path_entries = vec![node_dir];
    path_entries.extend(std::env::split_paths(&existing_path));
    let joined_path = std::env::join_paths(path_entries).unwrap_or(existing_path);

    let mut cmd = tokio::process::Command::new(&node);
    cmd.arg(&cli)
        .arg("install")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("PATH", joined_path)
        .env("CI", "1")
        .env("CCURSOR_CURSOR_ROOT", app_root);
    apply_clean_env_tokio(&mut cmd);
    #[cfg(windows)]
    {
        cmd.creation_flags(0x08000000);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("无法启动 Node.js 运行 Cursor++ 安装器：{e}"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let work = async {
        let out_fut = async {
            if let Some(out) = stdout {
                pump_stream(out, progress).await;
            }
        };
        let err_fut = async {
            if let Some(err) = stderr {
                pump_stream(err, progress).await;
            }
        };
        let (_, _, status) = tokio::join!(out_fut, err_fut, child.wait());
        status
    };

    match tokio::time::timeout(Duration::from_secs(INSTALL_TIMEOUT_SECS), work).await {
        Err(_) => {
            let _ = child.kill().await;
            Err("Cursor++ 离线安装超时（3 分钟）".to_string())
        }
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(format!(
            "Cursor++ 离线安装失败（退出码 {}），详见上方日志",
            status.code().unwrap_or(-1)
        )),
        Ok(Err(e)) => Err(format!("Cursor++ 离线安装失败：{e}")),
    }
}

pub fn cursor_model_id(kiro_id: &str) -> String {
    if kiro_id == "auto" {
        return "kiro-auto".to_string();
    }
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(claude-(?:sonnet|haiku|opus|fable))-(\d+)\.(\d+)").unwrap());
    RE.replace(kiro_id, "$1-$2-$3").into_owned()
}

fn ccursor_effort(m: &KiroModelInfo, obj: &mut Map<String, Value>) {
    let levels: Vec<String> = m
        .effort
        .as_ref()
        .map(|e| {
            e.options
                .iter()
                .filter(|l| l.as_str() != "none")
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if levels.is_empty() {
        obj.insert("thinking".to_string(), Value::Bool(false));
        return;
    }
    let fallback = if levels.iter().any(|l| l == "medium") {
        "medium".to_string()
    } else {
        levels[levels.len() / 2].clone()
    };
    let level = m
        .effort
        .as_ref()
        .and_then(|e| e.default.as_ref())
        .filter(|d| levels.iter().any(|l| l == *d))
        .cloned()
        .unwrap_or(fallback);

    obj.insert("thinking".to_string(), Value::Bool(true));
    obj.insert("thinkingLevel".to_string(), Value::String(level));
    obj.insert(
        "parameters".to_string(),
        json!({ "thinking": true, "effort": levels }),
    );
}

fn build_cursor_provider(
    info: &ClientApplyInfo,
    protocol: Option<&str>,
    provider_name: Option<&str>,
) -> Value {
    let models: Vec<Value> = ordered_models(info)
        .iter()
        .map(|m| {
            let mut obj = Map::new();
            let id = cursor_model_id(&m.model_id);
            obj.insert("id".to_string(), Value::String(id));
            obj.insert("apiModel".to_string(), Value::String(m.model_id.clone()));
            obj.insert("displayName".to_string(), Value::String(kiro_label(m)));
            ccursor_effort(m, &mut obj);
            obj.insert(
                "contextTokenLimit".to_string(),
                json!(model_input_tokens(m)),
            );
            obj.insert(
                "maxOutputTokens".to_string(),
                json!(model_output_tokens(m)),
            );
            obj.insert("defaultOn".to_string(), Value::Bool(true));
            Value::Object(obj)
        })
        .collect();

    let (provider_type, base_url) = match protocol {
        Some("anthropic") => ("anthropic", info.base_url.clone()),
        Some("responses") => ("openai-responses", format!("{}/v1", info.base_url)),
        _ => ("openai-chat", format!("{}/v1", info.base_url)),
    };
    let name = provider_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Kiro Manager Lite");

    json!({
        "id": CCURSOR_PROVIDER_ID,
        "name": name,
        "type": provider_type,
        "baseUrl": base_url,
        "auth": { "kind": "apiKey", "value": info.api_key },
        "models": models
    })
}

/// 写入或更新 `kiro-proxy` 条目，保留用户自己的其它 provider；内容一致时不重写。
async fn ensure_provider(entry: Value) -> Result<(), String> {
    let file = ccursor_providers_path();
    let mut doc = read_json_object(&file).await.unwrap_or_default();
    let existing_providers = doc
        .get("providers")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    if existing_providers.iter().any(|p| {
        p.get("id").and_then(|v| v.as_str()) == Some(CCURSOR_PROVIDER_ID) && p == &entry
    }) {
        return Ok(());
    }

    let mut next_providers: Vec<Value> = existing_providers
        .into_iter()
        .filter(|p| p.get("id").and_then(|v| v.as_str()) != Some(CCURSOR_PROVIDER_ID))
        .collect();
    next_providers.push(entry);

    doc.insert("$schemaVersion".to_string(), json!(1));
    doc.insert("providers".to_string(), Value::Array(next_providers));
    write_json_file(&file, &Value::Object(doc), "  ", true).await
}

async fn disable_cursor_http2() -> Result<(), String> {
    let file = cursor_settings_path();
    let mut settings = read_json_object(&file).await.unwrap_or_default();
    if settings.get(HTTP2_KEY) == Some(&Value::Bool(true)) {
        return Ok(());
    }
    settings.insert(HTTP2_KEY.to_string(), Value::Bool(true));
    write_json_file(&file, &Value::Object(settings), "    ", false).await?;
    log("info", "[Proxy] 已为 Cursor 关闭 HTTP/2");
    Ok(())
}

async fn restore_cursor_http2(files: &[ProxyClientBackupFile]) -> Result<(), String> {
    let settings_file = cursor_settings_path();
    let settings_str = settings_file.to_string_lossy().into_owned();
    let Some(backup) = files.iter().find(|f| f.path == settings_str) else {
        return Ok(());
    };
    let Ok(mut settings) = read_json_object(&settings_file).await else {
        return Ok(());
    };
    if settings.get(HTTP2_KEY) != Some(&Value::Bool(true)) {
        return Ok(());
    }
    let previous = if backup.existed {
        serde_json::from_str::<Map<String, Value>>(&backup.content)
            .ok()
            .and_then(|m| m.get(HTTP2_KEY).cloned())
    } else {
        None
    };
    if previous == Some(Value::Bool(true)) {
        return Ok(());
    }
    if let Some(prev) = previous {
        settings.insert(HTTP2_KEY.to_string(), prev);
    } else {
        settings.remove(HTTP2_KEY);
    }
    if !backup.existed && settings.is_empty() {
        let _ = tokio::fs::remove_file(&settings_file).await;
    } else {
        write_json_file(&settings_file, &Value::Object(settings), "    ", false).await?;
    }
    Ok(())
}

async fn set_ccursor_byok_mode(mode: u8) -> Result<(), String> {
    let file = ccursor_routes_path();
    let Ok(mut routes) = read_json_object(&file).await else {
        return Ok(());
    };
    if routes.is_empty() {
        return Ok(());
    }
    if routes.get("byokMode").and_then(|v| v.as_u64()) == Some(mode as u64) {
        return Ok(());
    }
    routes.insert("byokMode".to_string(), json!(mode));
    routes.remove("redirect");
    write_json_file(&file, &Value::Object(routes), "  ", false).await?;
    let label = if mode != 0 { "开启" } else { "关闭" };
    log("info", &format!("[Proxy] Cursor BYOK 模式已{label}"));
    Ok(())
}

async fn ccursor_byok_on() -> bool {
    let Ok(routes) = read_json_object(&ccursor_routes_path()).await else {
        return false;
    };
    if routes.is_empty() {
        return false;
    }
    match routes.get("byokMode") {
        Some(Value::Number(n)) if n.as_u64() == Some(0) => false,
        Some(Value::Bool(false)) => false,
        Some(Value::String(s)) if s == "off" => false,
        _ => true,
    }
}

pub(crate) async fn apply_cursor(
    info: &ClientApplyInfo,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<(), String> {
    apply_cursor_with(info, None, None, progress).await
}

pub(crate) async fn apply_cursor_with(
    info: &ClientApplyInfo,
    protocol: Option<&str>,
    provider_name: Option<&str>,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<(), String> {
    let install_path = locate_client("cursor").await.path.ok_or_else(|| {
        "没有找到 Cursor，请先安装 Cursor 后重试".to_string()
    })?;
    let app_root = cursor_app_root(&install_path);

    if !is_patched_root(&app_root) {
        emit_progress("正在使用随包离线安装器安装 Cursor++…", progress);
        run_offline_installer(&app_root, progress).await?;
        if !is_patched_root(&app_root) {
            return Err(
                "Cursor++ 安装结束，但仍未检测到 extensions/cursor2plus/package.json，可能当前 Cursor 版本不受支持"
                    .to_string(),
            );
        }
        emit_progress("Cursor++ 补丁已就绪", progress);
    }

    set_ccursor_byok_mode(1).await?;
    emit_progress("写入 ~/.ccursor/providers.json（仅管理 kiro-proxy 条目）…", progress);
    ensure_provider(build_cursor_provider(info, protocol, provider_name)).await?;
    emit_progress("关闭 Cursor 的 HTTP/2…", progress);
    disable_cursor_http2().await?;
    emit_progress("完成，请完全退出并重新打开 Cursor", progress);
    Ok(())
}

pub(crate) async fn restore_cursor(
    files: &[ProxyClientBackupFile],
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<(), String> {
    emit_progress("移除 Cursor++ 里的 kiro-proxy provider…", progress);
    let providers_file = ccursor_providers_path();
    let providers_str = providers_file.to_string_lossy().into_owned();
    let original = files.iter().find(|f| f.path == providers_str);
    let mut others = 0usize;

    if let Ok(mut doc) = read_json_object(&providers_file).await {
        if let Some(arr) = doc.get("providers").and_then(|v| v.as_array()).cloned() {
            let rest: Vec<Value> = arr
                .into_iter()
                .filter(|p| p.get("id").and_then(|v| v.as_str()) != Some(CCURSOR_PROVIDER_ID))
                .collect();
            others = rest.len();
            if others == 0 && original.map(|b| !b.existed).unwrap_or(false) {
                let _ = tokio::fs::remove_file(&providers_file).await;
            } else {
                doc.insert("providers".to_string(), Value::Array(rest));
                write_json_file(&providers_file, &Value::Object(doc), "  ", true).await?;
            }
        }
    }

    if others == 0 {
        emit_progress("关闭 Cursor++ 的 BYOK 模式，Cursor 回到官方后端…", progress);
        set_ccursor_byok_mode(0).await?;
    }

    emit_progress("恢复 Cursor 的 HTTP/2 设置…", progress);
    restore_cursor_http2(files).await?;
    emit_progress("完成，重启 Cursor 后 HTTP/2 设置生效", progress);
    Ok(())
}

pub(crate) async fn cursor_applied(info: &ClientApplyInfo) -> bool {
    cursor_applied_with(info, None, None).await
}

pub(crate) async fn cursor_applied_with(
    info: &ClientApplyInfo,
    protocol: Option<&str>,
    provider_name: Option<&str>,
) -> bool {
    let expected = build_cursor_provider(info, protocol, provider_name);
    let Ok(doc) = read_json_object(&ccursor_providers_path()).await else {
        return false;
    };
    let matches = doc
        .get("providers")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|p| p.get("id").and_then(|v| v.as_str()) == Some(CCURSOR_PROVIDER_ID))
        })
        .map(|ours| ours == &expected)
        .unwrap_or(false);
    if !matches {
        return false;
    }
    if !ccursor_byok_on().await {
        return false;
    }
    let install_path = locate_client("cursor").await.path;
    match install_path {
        Some(p) => is_patched_root(&cursor_app_root(&p)),
        None => false,
    }
}

pub(crate) async fn cursor_running() -> bool {
    app_running("cursor", &["-x", "Cursor"]).await
}

pub(crate) async fn open_cursor() -> Result<(), String> {
    restart_mac_app(
        "Cursor",
        "cursor",
        AppRef::Id(CURSOR_BUNDLE_ID),
        &["-x", "Cursor"],
        Some("代为重启目前只支持 macOS 和 Windows，请手动完全退出 Cursor 后重新打开"),
        Some("Cursor 没能自动退出（可能有未保存的文件在等你确认），请手动退出后再打开"),
        None,
    )
    .await
}

pub(crate) async fn cursor_warning(
    install_hint: Option<String>,
    install_path: Option<&str>,
) -> Option<String> {
    if install_hint.is_some() {
        return install_hint;
    }
    if cursor_patched(install_path).await {
        return None;
    }
    if find_node_binary().is_none() {
        return Some("未检测到 Node.js，首次接入 Cursor 需要 Node.js 18+ 运行随包离线安装器".to_string());
    }
    if ccursor_providers_path().exists() {
        Some("Cursor 更新后 Cursor++ 补丁被还原了。点「一键写入」会用随包离线安装器重新打补丁".to_string())
    } else {
        Some("首次写入会使用随包离线 Cursor++ 安装器给 Cursor 打补丁（无需联网）".to_string())
    }
}
