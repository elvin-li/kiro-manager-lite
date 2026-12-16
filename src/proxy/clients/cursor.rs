use super::install::{find_binary, locate_client};
use super::{
    app_running, home_dir, kiro_label, model_input_tokens, model_output_tokens, ordered_models,
    read_json_object, restart_mac_app, win_spawnable, write_json_file, AppRef, ClientApplyInfo,
};
use crate::logging::log;
use crate::store::ProxyClientBackupFile;
use crate::types::KiroModelInfo;
use crate::util_child_env::apply_clean_env_tokio;
use crate::utils::{read_text_if_exists, write_file_atomic};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};

const CCURSOR_HOOK_MARKER: &str = "/* CURSOR-BYOK-HOOK-START */";
const CCURSOR_PROVIDER_ID: &str = "kiro-proxy";
const CURSOR_BUNDLE_ID: &str = "com.todesktop.230313mzl4w4u92";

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
        Path::new(install_path)
            .parent()
            .unwrap_or_else(|| Path::new(install_path))
            .join("resources")
            .join("app")
    }
}

pub(crate) async fn cursor_patched(install_path: Option<&str>) -> bool {
    let Some(install) = install_path else {
        return false;
    };
    let root = cursor_app_root(install);
    if !root
        .join("extensions")
        .join("cursor2plus")
        .join("package.json")
        .exists()
    {
        return false;
    }
    let workbench = root
        .join("out")
        .join("vs")
        .join("workbench")
        .join("workbench.desktop.main.js");
    let Ok(mut file) = tokio::fs::File::open(&workbench).await else {
        return false;
    };
    let mut buf = vec![0u8; 120_000];
    let mut total = 0usize;
    while total < buf.len() {
        match file.read(&mut buf[total..]).await {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(_) => return false,
        }
    }
    String::from_utf8_lossy(&buf[..total]).contains(CCURSOR_HOOK_MARKER)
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
                        progress(text);
                    }
                }
            }
        }
    }
    let rest = ANSI_RE.replace_all(&carry, "");
    let text = rest.trim();
    if !text.is_empty() {
        progress(text);
    }
}

async fn run_ccursor(
    action: &str,
    progress: &(dyn Fn(&str) + Send + Sync),
    app_root: Option<&Path>,
) -> Result<(), String> {
    let npx = find_binary("npx", &[]).ok_or_else(|| {
        "没有找到 Node.js（需要 npx 来安装 CCursor）。请先安装 Node.js 18 以上版本：https://nodejs.org"
            .to_string()
    })?;
    let node_or_npx = find_binary("node", &[]).unwrap_or_else(|| npx.clone());
    let node_dir = Path::new(&node_or_npx)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default();

    let existing_path = std::env::var_os("PATH").unwrap_or_default();
    let mut path_entries = vec![node_dir];
    path_entries.extend(std::env::split_paths(&existing_path));
    let joined_path = std::env::join_paths(path_entries).unwrap_or(existing_path);

    let (file, args, raw_cmdline) = win_spawnable(&npx, &["-y", "@cometix/ccursor@latest", action]);
    let mut cmd = tokio::process::Command::new(&file);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Some(raw) = raw_cmdline {
            cmd.raw_arg(raw);
        } else {
            cmd.args(&args);
        }
        cmd.creation_flags(0x08000000);
    }
    #[cfg(not(windows))]
    {
        let _ = raw_cmdline;
        cmd.args(&args);
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("PATH", joined_path)
        .env("CI", "1");
    if let Some(root) = app_root {
        cmd.env("CCURSOR_CURSOR_ROOT", root);
    }
    apply_clean_env_tokio(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("无法启动 npx：{e}"))?;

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

    match tokio::time::timeout(Duration::from_secs(300), work).await {
        Err(_) => {
            let _ = child.kill().await;
            Err("CCursor 安装超时（5 分钟），请检查网络后重试".to_string())
        }
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(format!(
            "CCursor {action} 失败（退出码 {}），详见上面的日志",
            status.code().unwrap_or(-1)
        )),
        Ok(Err(e)) => Err(format!("无法启动 npx：{e}")),
    }
}

fn kiro_id_to_ccursor_id(kiro_id: &str) -> String {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(claude-(?:sonnet|haiku|opus|fable))-(\d+)\.(\d+)").unwrap());
    RE.replace(kiro_id, "$1-$2-$3").into_owned()
}

async fn ensure_ccursor_catalog(models: &[KiroModelInfo]) {
    let catalog_path = ccursor_dir().join("models-catalog.json");
    let Ok(Some(raw)) = read_text_if_exists(&catalog_path).await else {
        return;
    };
    let Ok(mut catalog) = serde_json::from_str::<Map<String, Value>>(&raw) else {
        return;
    };
    let mut changed = false;

    for m in models {
        if m.model_id == "auto" {
            continue;
        }
        let cc_id = kiro_id_to_ccursor_id(&m.model_id);
        let provider_key = if m.model_id.starts_with("claude") {
            "anthropic"
        } else {
            "openai"
        };
        let Some(provider_obj) = catalog.get_mut(provider_key).and_then(|v| v.as_object_mut())
        else {
            continue;
        };
        if !provider_obj
            .get("models")
            .map(|v| v.is_object())
            .unwrap_or(false)
        {
            provider_obj.insert("models".to_string(), Value::Object(Map::new()));
        }
        let models_map = provider_obj
            .get_mut("models")
            .and_then(|v| v.as_object_mut())
            .unwrap();
        if models_map.contains_key(&cc_id) {
            continue;
        }
        let has_effort = m
            .effort
            .as_ref()
            .map(|e| !e.options.is_empty())
            .unwrap_or(false);
        models_map.insert(
            cc_id.clone(),
            json!({
                "id": cc_id,
                "name": kiro_label(m),
                "limit": {
                    "context": model_input_tokens(m),
                    "output": model_output_tokens(m)
                },
                "reasoning": has_effort,
                "tool_call": true,
                "modalities": { "input": ["text", "image"], "output": ["text"] }
            }),
        );
        changed = true;
    }

    if changed {
        if let Ok(json_str) = serde_json::to_string(&catalog) {
            let payload = format!("{json_str}\n");
            let _ = write_file_atomic(&catalog_path, payload.as_bytes(), None).await;
        }
    }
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

fn build_ccursor_providers(info: &ClientApplyInfo) -> Value {
    let models: Vec<Value> = ordered_models(info)
        .iter()
        .map(|m| {
            let mut obj = Map::new();
            let id = if m.model_id == "auto" {
                "kiro-auto".to_string()
            } else {
                kiro_id_to_ccursor_id(&m.model_id)
            };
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

    json!({
        "$schemaVersion": 1,
        "providers": [
            {
                "id": CCURSOR_PROVIDER_ID,
                "name": "Kiro Manager Lite",
                "type": "openai-chat",
                "baseUrl": format!("{}/v1", info.base_url),
                "auth": { "kind": "apiKey", "value": info.api_key },
                "models": models
            }
        ]
    })
}

async fn disable_cursor_http2() -> Result<(), String> {
    let file = cursor_settings_path();
    let mut settings = read_json_object(&file).await.unwrap_or_default();
    if settings.get("cursor.general.disableHttp2") == Some(&Value::Bool(true)) {
        return Ok(());
    }
    settings.insert(
        "cursor.general.disableHttp2".to_string(),
        Value::Bool(true),
    );
    write_json_file(&file, &Value::Object(settings), "    ", false).await?;
    log(
        "info",
        "[Proxy] 已为 Cursor 关闭 HTTP/2（CCursor 的路由器只认 HTTP/1.1）",
    );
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
    log("info", &format!("[Proxy] CCursor BYOK 模式已{label}"));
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
    let install_path = locate_client("cursor").await.path;
    if !cursor_patched(install_path.as_deref()).await {
        progress("Cursor 上没有 CCursor 补丁（首次使用，或 Cursor 更新后被还原），开始安装…");
        let root = install_path.as_deref().map(cursor_app_root);
        run_ccursor("install", progress, root.as_deref()).await?;
        if !cursor_patched(install_path.as_deref()).await {
            return Err(
                "CCursor 安装结束，但 Cursor 上仍检测不到补丁。可能是当前 Cursor 版本还不受支持，详见上面的日志"
                    .to_string(),
            );
        }
        progress("CCursor 补丁已就绪");
    }

    set_ccursor_byok_mode(1).await?;
    progress("写入模型目录与 provider 配置…");
    ensure_ccursor_catalog(&info.models).await;
    write_json_file(
        &ccursor_providers_path(),
        &build_ccursor_providers(info),
        "  ",
        false,
    )
    .await?;
    progress("关闭 Cursor 的 HTTP/2…");
    disable_cursor_http2().await?;
    progress("完成，请完全退出并重新打开 Cursor");
    Ok(())
}

pub(crate) async fn restore_cursor(
    files: &[ProxyClientBackupFile],
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<(), String> {
    progress("移除 Cursor++ 里的 Kiro provider…");
    let providers_file = ccursor_providers_path();
    let mut others = 0usize;
    if let Ok(mut doc) = read_json_object(&providers_file).await {
        if let Some(arr) = doc.get("providers").and_then(|v| v.as_array()).cloned() {
            let rest: Vec<Value> = arr
                .into_iter()
                .filter(|p| {
                    p.get("id").and_then(|v| v.as_str()) != Some(CCURSOR_PROVIDER_ID)
                })
                .collect();
            others = rest.len();
            doc.insert("providers".to_string(), Value::Array(rest));
            write_json_file(&providers_file, &Value::Object(doc), "  ", false).await?;
        }
    }

    if others == 0 {
        progress("关闭 CCursor 的 BYOK 模式，Cursor 回到官方后端…");
        set_ccursor_byok_mode(0).await?;
    }

    progress("恢复 Cursor 的 HTTP/2 设置…");
    let settings_file = cursor_settings_path();
    let settings_str = settings_file.to_string_lossy().into_owned();
    let settings_backup = files.iter().find(|f| f.path == settings_str);
    let original: Map<String, Value> = settings_backup
        .filter(|b| b.existed)
        .and_then(|b| serde_json::from_str::<Map<String, Value>>(&b.content).ok())
        .unwrap_or_default();

    let key = "cursor.general.disableHttp2";
    if let Ok(mut settings) = read_json_object(&settings_file).await {
        if settings.contains_key(key) {
            if let Some(orig_val) = original.get(key) {
                settings.insert(key.to_string(), orig_val.clone());
            } else {
                settings.remove(key);
            }
            write_json_file(&settings_file, &Value::Object(settings), "    ", false).await?;
        }
    }
    progress("完成，重启 Cursor 后 HTTP/2 设置生效");
    Ok(())
}

pub(crate) async fn cursor_applied(info: &ClientApplyInfo) -> bool {
    let content = read_text_if_exists(&ccursor_providers_path())
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    if !content.contains(&info.base_url) || !content.contains(CCURSOR_PROVIDER_ID) {
        return false;
    }
    if !ccursor_byok_on().await {
        return false;
    }
    let install_path = locate_client("cursor").await.path;
    cursor_patched(install_path.as_deref()).await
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
    if ccursor_providers_path().exists() {
        Some("Cursor 更新后 CCursor 补丁被还原了，Cursor 里只剩官方模型。点「一键写入」会重新打补丁（约一两分钟）".to_string())
    } else {
        Some("首次写入会自动下载安装 CCursor（约 33MB，需要 Node.js 与网络），耗时一两分钟".to_string())
    }
}
