// 应用内更新：断点续传下载安装包、SHA-256 校验，以及拉起独立安装助手后正常退出
use crate::logging::log;
use crate::net::http_stream;
use crate::types::{UpdateAsset, UpdateProgress};
use crate::updater::{compare_versions, resolve_update_asset};
use crate::util_child_env::apply_clean_env;
use futures_util::StreamExt;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, Emitter, Runtime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

const STALL_TIMEOUT_MS: u64 = 60_000;
const PROGRESS_INTERVAL_MS: u64 = 200;
const WAIT_EXIT_SECONDS: u64 = 45;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DownloadMeta {
    version: String,
    name: String,
    size: u64,
    sha256: String,
}

struct InstallerRuntime {
    state: UpdateProgress,
    cancel_token: Option<CancellationToken>,
    ready_file: Option<PathBuf>,
    cleanup_started: bool,
}

static RUNTIME: OnceLock<Mutex<InstallerRuntime>> = OnceLock::new();
static CLEANUP_LOCK: OnceLock<tokio::sync::Mutex<bool>> = OnceLock::new();
static PROGRESS_APP: OnceLock<Mutex<Option<AppHandle>>> = OnceLock::new();

fn idle_state() -> UpdateProgress {
    UpdateProgress {
        phase: "idle".to_string(),
        version: String::new(),
        file_name: String::new(),
        received: 0,
        total: 0,
        speed: 0.0,
        error: None,
        expected_sha256: None,
        actual_sha256: None,
    }
}

fn runtime() -> &'static Mutex<InstallerRuntime> {
    RUNTIME.get_or_init(|| {
        Mutex::new(InstallerRuntime {
            state: idle_state(),
            cancel_token: None,
            ready_file: None,
            cleanup_started: false,
        })
    })
}

fn cleanup_lock() -> &'static tokio::sync::Mutex<bool> {
    CLEANUP_LOCK.get_or_init(|| tokio::sync::Mutex::new(false))
}

fn progress_app_slot() -> &'static Mutex<Option<AppHandle>> {
    PROGRESS_APP.get_or_init(|| Mutex::new(None))
}

fn update_dir() -> PathBuf {
    std::env::temp_dir().join("kiro-manager-lite-update")
}

fn meta_file_of(target: &Path) -> PathBuf {
    PathBuf::from(format!("{}.meta.json", target.to_string_lossy()))
}

fn part_file_of(target: &Path) -> PathBuf {
    PathBuf::from(format!("{}.part", target.to_string_lossy()))
}

fn meta_name_of(file_name: &str) -> String {
    format!("{file_name}.meta.json")
}

fn part_name_of(file_name: &str) -> String {
    format!("{file_name}.part")
}

/// 初始化安装器并清理过期临时文件
pub fn init_update_installer(app: AppHandle) {
    *progress_app_slot().lock().unwrap() = Some(app);
    let should_spawn = {
        let mut g = runtime().lock().unwrap();
        if g.cleanup_started {
            false
        } else {
            g.cleanup_started = true;
            true
        }
    };
    if should_spawn {
        tauri::async_runtime::spawn(async {
            ensure_cleanup_done().await;
        });
    }
}

async fn ensure_cleanup_done() {
    let mut done = cleanup_lock().lock().await;
    if *done {
        return;
    }
    cleanup_update_dir().await;
    *done = true;
}

async fn cleanup_update_dir() {
    let dir = update_dir();
    let Ok(mut rd) = tokio::fs::read_dir(&dir).await else {
        return;
    };
    let mut names = Vec::new();
    while let Ok(Some(entry)) = rd.next_entry().await {
        if let Ok(name) = entry.file_name().into_string() {
            names.push(name);
        }
    }

    let current = env!("CARGO_PKG_VERSION");
    let mut keep = HashSet::new();
    for name in &names {
        let Some(file_name) = name.strip_suffix(".meta.json") else {
            continue;
        };
        if let Some(meta) = read_meta(&dir.join(name)).await {
            if meta.name == file_name && compare_versions(&meta.version, current) > 0 {
                keep.insert(name.clone());
                keep.insert(file_name.to_string());
                keep.insert(part_name_of(file_name));
            }
        }
    }

    for name in names {
        if !keep.contains(&name) {
            let p = dir.join(&name);
            let _ = if p.is_dir() {
                tokio::fs::remove_dir_all(&p).await
            } else {
                tokio::fs::remove_file(&p).await
            };
        }
    }
}

async fn read_meta(file: &Path) -> Option<DownloadMeta> {
    let text = tokio::fs::read_to_string(file).await.ok()?;
    serde_json::from_str::<DownloadMeta>(&text).ok()
}

async fn file_size(file: &Path) -> Option<u64> {
    tokio::fs::metadata(file).await.ok().map(|m| m.len())
}

async fn prepare_resume(
    asset: &UpdateAsset,
    version: &str,
    target: &Path,
    partial: &Path,
) -> Result<u64, String> {
    let meta_file = meta_file_of(target);
    let meta = read_meta(&meta_file).await;
    let same_asset = meta
        .as_ref()
        .map(|m| m.name == asset.name && m.size == asset.size && m.sha256 == asset.sha256)
        .unwrap_or(false);

    if same_asset {
        if file_size(target).await == Some(asset.size) {
            let _ = tokio::fs::remove_file(partial).await;
            tokio::fs::rename(target, partial)
                .await
                .map_err(|e| e.to_string())?;
        }
        if let Some(size) = file_size(partial).await {
            if size <= asset.size {
                return Ok(size);
            }
        }
    }

    let _ = tokio::fs::remove_file(target).await;
    let _ = tokio::fs::remove_file(partial).await;
    let fresh = DownloadMeta {
        version: version.to_string(),
        name: asset.name.clone(),
        size: asset.size,
        sha256: asset.sha256.clone(),
    };
    let json = serde_json::to_string(&fresh).map_err(|e| e.to_string())?;
    tokio::fs::write(&meta_file, json.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    Ok(0)
}

async fn remove_other_downloads(file_name: &str) {
    let dir = update_dir();
    let Ok(mut rd) = tokio::fs::read_dir(&dir).await else {
        return;
    };
    let own: HashSet<String> = [
        file_name.to_string(),
        part_name_of(file_name),
        meta_name_of(file_name),
    ]
    .into_iter()
    .collect();

    while let Ok(Some(entry)) = rd.next_entry().await {
        if let Ok(name) = entry.file_name().into_string() {
            if !own.contains(&name) {
                let p = entry.path();
                let _ = if p.is_dir() {
                    tokio::fs::remove_dir_all(&p).await
                } else {
                    tokio::fs::remove_file(&p).await
                };
            }
        }
    }
}

pub fn get_update_progress() -> UpdateProgress {
    runtime().lock().unwrap().state.clone()
}

fn emit_progress<R: Runtime>(app: Option<&AppHandle<R>>, progress: &UpdateProgress) {
    if let Some(a) = app {
        let _ = a.emit("update:progress", progress);
    } else if let Some(a) = progress_app_slot().lock().unwrap().as_ref() {
        let _ = a.emit("update:progress", progress);
    }
}

fn set_state<R: Runtime>(
    app: Option<&AppHandle<R>>,
    mutator: impl FnOnce(&mut UpdateProgress),
    emit: bool,
) -> UpdateProgress {
    let snapshot = {
        let mut g = runtime().lock().unwrap();
        mutator(&mut g.state);
        g.state.clone()
    };
    if emit {
        emit_progress(app, &snapshot);
    }
    snapshot
}

fn safe_file_name(name: &str) -> Result<String, String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[\w.-]+$").unwrap());
    if !re.is_match(name) || name.contains("..") {
        return Err("安装包文件名不合法".to_string());
    }
    Ok(name.to_string())
}

fn content_range_start(value: Option<&str>) -> Option<u64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?i)^bytes\s+(\d+)-").unwrap());
    let caps = re.captures(value?)?;
    caps.get(1)?.as_str().parse::<u64>().ok()
}

async fn hash_prefix(file: &Path, length: u64, hasher: &mut Sha256) -> Result<(), String> {
    if length == 0 {
        return Ok(());
    }
    let mut f = tokio::fs::File::open(file)
        .await
        .map_err(|e| e.to_string())?;
    let mut remaining = length;
    let mut buf = vec![0u8; 64 * 1024];
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        let n = f
            .read(&mut buf[..to_read])
            .await
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("续传读取本地文件提前结束".to_string());
        }
        hasher.update(&buf[..n]);
        remaining -= n as u64;
    }
    Ok(())
}

async fn stream_to_file<R: Runtime>(
    app: &AppHandle<R>,
    asset: &UpdateAsset,
    partial: &Path,
    token: &CancellationToken,
    initial_offset: u64,
) -> Result<String, String> {
    let mut offset = initial_offset;

    for _round in 0..2 {
        let mut hasher = Sha256::new();
        if offset == asset.size {
            set_state(Some(app), |s| s.received = offset, true);
            hash_prefix(partial, offset, &mut hasher).await?;
            return Ok(hex::encode(hasher.finalize()));
        }

        let ua = format!("kiro-manager-lite/{}", env!("CARGO_PKG_VERSION"));
        let range_val = if offset > 0 {
            Some(format!("bytes={offset}-"))
        } else {
            None
        };
        let mut headers: Vec<(&str, &str)> = vec![
            ("User-Agent", ua.as_str()),
            ("Accept", "application/octet-stream"),
        ];
        if let Some(ref rv) = range_val {
            headers.push(("Range", rv.as_str()));
        }

        let res = http_stream(
            &asset.url,
            "GET",
            &headers,
            None,
            30_000,
            Some(token.clone()),
        )
        .await?;

        let status = res.status().as_u16();
        let mut start = 0u64;
        if offset > 0 {
            let cr = res
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok());
            let bad_range = status == 416 || (status == 206 && content_range_start(cr) != Some(offset));
            if bad_range {
                drop(res);
                log(
                    "warn",
                    &format!("[Update] 续传请求返回 {status}，改为从头下载"),
                );
                let _ = tokio::fs::remove_file(partial).await;
                offset = 0;
                continue;
            }
            if status == 206 {
                start = offset;
            }
        }

        if !res.status().is_success() {
            return Err(format!("下载失败：GitHub 返回 {status}"));
        }

        if start > 0 {
            hash_prefix(partial, start, &mut hasher).await?;
        }

        let mut out = if start > 0 {
            tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(partial)
                .await
                .map_err(|e| e.to_string())?
        } else {
            tokio::fs::File::create(partial)
                .await
                .map_err(|e| e.to_string())?
        };

        let mut received = start;
        set_state(Some(app), |s| s.received = received, true);

        let mut stream = res.bytes_stream();
        let mut last_emit = tokio::time::Instant::now();
        let mut window_start = tokio::time::Instant::now();
        let mut window_bytes: u64 = 0;

        loop {
            let next_chunk = tokio::select! {
                _ = token.cancelled() => {
                    let _ = out.flush().await;
                    return Err("已取消".to_string());
                }
                _ = tokio::time::sleep(std::time::Duration::from_millis(STALL_TIMEOUT_MS)) => {
                    let _ = out.flush().await;
                    return Err("下载长时间没有进展，已中断，请检查网络或代理后重试".to_string());
                }
                item = stream.next() => item,
            };

            let Some(chunk_res) = next_chunk else {
                break;
            };
            let chunk = chunk_res.map_err(|e| e.to_string())?;
            if token.is_cancelled() {
                let _ = out.flush().await;
                return Err("已取消".to_string());
            }

            hasher.update(&chunk);
            out.write_all(&chunk).await.map_err(|e| e.to_string())?;
            let len = chunk.len() as u64;
            received += len;
            window_bytes += len;

            let now = tokio::time::Instant::now();
            if now.duration_since(last_emit).as_millis() as u64 >= PROGRESS_INTERVAL_MS {
                let elapsed = now.duration_since(window_start).as_secs_f64();
                let speed = if elapsed > 0.0 {
                    (window_bytes as f64 / elapsed).round()
                } else {
                    0.0
                };
                if now.duration_since(window_start).as_millis() >= 2000 {
                    window_start = now;
                    window_bytes = 0;
                }
                last_emit = now;
                set_state(
                    Some(app),
                    |s| {
                        s.received = received;
                        s.speed = speed;
                    },
                    true,
                );
            }
        }

        out.flush().await.map_err(|e| e.to_string())?;
        set_state(Some(app), |s| s.received = received, true);
        return Ok(hex::encode(hasher.finalize()));
    }

    Err("下载失败，请重试".to_string())
}

/// 下载并校验指定版本的安装包（支持断点续传与进度事件推送）
pub async fn download_update<R: Runtime>(
    app: &AppHandle<R>,
    version: &str,
) -> Result<UpdateProgress, String> {
    static VER_RE: OnceLock<Regex> = OnceLock::new();
    let ver_re =
        VER_RE.get_or_init(|| Regex::new(r"^\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?$").unwrap());
    if !ver_re.is_match(version) {
        return Err("版本号不合法".to_string());
    }

    {
        let g = runtime().lock().unwrap();
        if g.state.phase == "downloading" || g.state.phase == "verifying" {
            return Ok(g.state.clone());
        }
        if g.state.phase == "installing" {
            return Err("正在安装更新".to_string());
        }
        if g.state.phase == "ready"
            && g.state.version == version
            && g.ready_file.as_ref().map(|p| p.exists()).unwrap_or(false)
        {
            let snap = g.state.clone();
            drop(g);
            emit_progress(Some(app), &snap);
            return Ok(snap);
        }
    }

    let token = CancellationToken::new();
    {
        let mut g = runtime().lock().unwrap();
        g.ready_file = None;
        g.cancel_token = Some(token.clone());
        g.state = UpdateProgress {
            phase: "downloading".to_string(),
            version: version.to_string(),
            ..idle_state()
        };
    }
    emit_progress(Some(app), &get_update_progress());

    let asset = match resolve_update_asset(version).await {
        Ok(a) => a,
        Err(err) => {
            runtime().lock().unwrap().cancel_token = None;
            return Ok(set_state(
                Some(app),
                |s| {
                    s.phase = "error".to_string();
                    s.error = Some(err);
                },
                true,
            ));
        }
    };

    if token.is_cancelled() {
        runtime().lock().unwrap().cancel_token = None;
        return Ok(set_state(
            Some(app),
            |s| s.phase = "canceled".to_string(),
            true,
        ));
    }

    let file_name = match safe_file_name(&asset.name) {
        Ok(n) => n,
        Err(err) => {
            runtime().lock().unwrap().cancel_token = None;
            return Ok(set_state(
                Some(app),
                |s| {
                    s.phase = "error".to_string();
                    s.error = Some(err);
                },
                true,
            ));
        }
    };

    set_state(
        Some(app),
        |s| {
            s.file_name = file_name.clone();
            s.total = asset.size;
            s.expected_sha256 = Some(asset.sha256.clone());
            s.actual_sha256 = None;
        },
        true,
    );

    let dir = update_dir();
    let target = dir.join(&file_name);
    let partial = part_file_of(&target);
    let mut discard = false;

    let res: Result<(), String> = async {
        ensure_cleanup_done().await;
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| e.to_string())?;
        remove_other_downloads(&file_name).await;
        let offset = prepare_resume(&asset, version, &target, &partial).await?;
        if offset > 0 {
            log(
                "info",
                &format!("[Update] 从 {offset} / {} 字节处继续下载", asset.size),
            );
        }

        let hash = stream_to_file(app, &asset, &partial, &token, offset).await?;
        set_state(
            Some(app),
            |s| {
                s.phase = "verifying".to_string();
                s.speed = 0.0;
                s.actual_sha256 = Some(hash.clone());
            },
            true,
        );

        let actual_size = file_size(&partial).await.unwrap_or(0);
        if actual_size != asset.size {
            discard = true;
            return Err(format!(
                "下载的文件大小不对（{actual_size} / {} 字节），可能下载不完整，请重试",
                asset.size
            ));
        }
        if hash != asset.sha256 {
            discard = true;
            return Err(
                "安装包校验失败（sha256 不一致），文件可能损坏或被篡改，已删除，请重试"
                    .to_string(),
            );
        }

        let _ = tokio::fs::remove_file(&target).await;
        tokio::fs::rename(&partial, &target)
            .await
            .map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ =
                tokio::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).await;
        }
        Ok(())
    }
    .await;

    match res {
        Ok(()) => {
            let snap = {
                let mut g = runtime().lock().unwrap();
                g.ready_file = Some(target.clone());
                g.cancel_token = None;
                g.state.phase = "ready".to_string();
                g.state.received = asset.size;
                g.state.clone()
            };
            emit_progress(Some(app), &snap);
            log(
                "info",
                &format!("[Update] 安装包已就绪：{}", target.display()),
            );
            Ok(snap)
        }
        Err(err) => {
            if discard {
                let _ = tokio::fs::remove_file(&partial).await;
                let _ = tokio::fs::remove_file(meta_file_of(&target)).await;
            }
            runtime().lock().unwrap().cancel_token = None;
            if token.is_cancelled() {
                log("info", "[Update] 用户取消了下载");
                Ok(set_state(
                    Some(app),
                    |s| {
                        s.phase = "canceled".to_string();
                        s.speed = 0.0;
                    },
                    true,
                ))
            } else {
                log("warn", &format!("[Update] 下载失败：{err}"));
                Ok(set_state(
                    Some(app),
                    |s| {
                        s.phase = "error".to_string();
                        s.speed = 0.0;
                        s.error = Some(err);
                    },
                    true,
                ))
            }
        }
    }
}

/// 取消正在进行的下载（保留 .part 以便续传）；若已就绪则丢弃安装包
pub async fn cancel_update() -> Result<UpdateProgress, String> {
    let (token_opt, ready_opt) = {
        let mut g = runtime().lock().unwrap();
        if g.state.phase == "installing" {
            return Err("已开始安装，无法取消".to_string());
        }
        if let Some(ref tok) = g.cancel_token {
            (Some(tok.clone()), None)
        } else {
            let rf = g.ready_file.take();
            (None, rf)
        }
    };

    if let Some(tok) = token_opt {
        tok.cancel();
        return Ok(get_update_progress());
    }

    if let Some(rf) = ready_opt {
        let _ = tokio::fs::remove_file(&rf).await;
    }
    let snap = set_state::<tauri::Wry>(
        None,
        |s| {
            *s = UpdateProgress {
                phase: "canceled".to_string(),
                ..idle_state()
            };
        },
        true,
    );
    Ok(snap)
}

// ============ 安装 ============

#[cfg(unix)]
fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(windows)]
fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(unix)]
fn sh_wait_for_exit(pid: u32) -> String {
    format!(
        "PID={pid}\ni=0\nwhile kill -0 \"$PID\" 2>/dev/null; do\n  sleep 0.5\n  i=$((i+1))\n  if [ \"$i\" -eq {} ]; then kill -TERM \"$PID\" 2>/dev/null; fi\n  if [ \"$i\" -ge {} ]; then break; fi\ndone",
        WAIT_EXIT_SECONDS * 2,
        WAIT_EXIT_SECONDS * 2 + 20
    )
}

#[cfg(target_os = "macos")]
fn mac_script(pkg: &str) -> String {
    let installed = "/Applications/Kiro Manager Lite.app";
    let current_bundle = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().and_then(|p| p.parent()).and_then(|p| p.parent()).map(Path::to_path_buf))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("app"));

    let relaunch = match current_bundle {
        Some(cur) => {
            let cur_str = cur.to_string_lossy();
            format!(
                "if [ -d {} ]; then /usr/bin/open {}; else /usr/bin/open {}; fi",
                sh_quote(installed),
                sh_quote(installed),
                sh_quote(&cur_str)
            )
        }
        None => format!(
            "if [ -d {} ]; then /usr/bin/open {}; fi",
            sh_quote(installed),
            sh_quote(installed)
        ),
    };

    [
        "#!/bin/sh".to_string(),
        sh_wait_for_exit(std::process::id()),
        format!(
            "/usr/bin/xattr -d com.apple.quarantine {} 2>/dev/null",
            sh_quote(pkg)
        ),
        format!("/usr/bin/open -W {}", sh_quote(pkg)),
        relaunch,
        format!("rm -f {}", sh_quote(pkg)),
        "rm -f \"$0\"".to_string(),
    ]
    .join("\n")
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn linux_script(file: &str, app_image: &str) -> String {
    [
        "#!/bin/sh".to_string(),
        sh_wait_for_exit(std::process::id()),
        format!(
            "cp -f {} {}.new && chmod +x {}.new && mv -f {}.new {}",
            sh_quote(file),
            sh_quote(app_image),
            sh_quote(app_image),
            sh_quote(app_image),
            sh_quote(app_image)
        ),
        format!("nohup {} >/dev/null 2>&1 &", sh_quote(app_image)),
        format!("rm -f {}", sh_quote(file)),
        "rm -f \"$0\"".to_string(),
    ]
    .join("\n")
}

#[cfg(windows)]
fn windows_script(exe: &str) -> String {
    [
        format!("$target = {}", std::process::id()),
        format!("Wait-Process -Id $target -Timeout {WAIT_EXIT_SECONDS} -ErrorAction SilentlyContinue"),
        "if (Get-Process -Id $target -ErrorAction SilentlyContinue) { Stop-Process -Id $target -Force -ErrorAction SilentlyContinue; Start-Sleep -Seconds 2 }".to_string(),
        format!("Start-Process -FilePath {}", ps_quote(exe)),
        "Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue".to_string(),
    ]
    .join("\r\n")
}

async fn launch_helper(file: &Path) -> Result<(), String> {
    let dir = update_dir();
    let file_str = file.to_string_lossy().into_owned();

    #[cfg(target_os = "macos")]
    {
        let script = dir.join("install.sh");
        tokio::fs::write(&script, mac_script(&file_str).as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ =
                tokio::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).await;
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.arg(&script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_clean_env(&mut cmd);
        cmd.spawn()
            .map_err(|e| format!("无法启动安装助手：{e}"))?;
        return Ok(());
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let script = dir.join("install.ps1");
        let ps_content = format!("\u{feff}{}", windows_script(&file_str));
        tokio::fs::write(&script, ps_content.as_bytes())
            .await
            .map_err(|e| e.to_string())?;

        let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_string());
        let mut cmd = Command::new(comspec);
        cmd.raw_arg(
            "/d /s /c \"start \"\" /b powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -File \"%KML_UPDATE_SCRIPT%\"\"",
        )
        .env("KML_UPDATE_SCRIPT", &script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
        apply_clean_env(&mut cmd);
        cmd.spawn()
            .map_err(|e| format!("无法启动安装助手：{e}"))?;
        return Ok(());
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let app_image = std::env::var("APPIMAGE")
            .ok()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "当前不是以 AppImage 方式运行，无法自动替换，请前往 GitHub 手动下载".to_string()
            })?;
        let parent = Path::new(&app_image)
            .parent()
            .ok_or_else(|| "无法解析 AppImage 目录".to_string())?;
        // Check directory writable by probing metadata / temp check
        let probe = parent.join(format!(".kml-write-probe-{}", std::process::id()));
        if tokio::fs::File::create(&probe).await.is_err() {
            return Err(format!(
                "没有写入 {} 的权限，无法替换 AppImage，请手动更新",
                parent.display()
            ));
        }
        let _ = tokio::fs::remove_file(&probe).await;

        let script = dir.join("install.sh");
        tokio::fs::write(&script, linux_script(&file_str, &app_image).as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ =
                tokio::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).await;
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.arg(&script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_clean_env(&mut cmd);
        for key in ["APPIMAGE", "APPDIR", "OWD", "ARGV0"] {
            cmd.env_remove(key);
        }
        cmd.spawn()
            .map_err(|e| format!("无法启动安装助手：{e}"))?;
        Ok(())
    }
}

/// 安装已下载的更新：拉起平台安装助手后正常退出
pub async fn install_update<R: Runtime>(app: &AppHandle<R>) -> Result<Value, String> {
    let ready_file = {
        let g = runtime().lock().unwrap();
        if g.state.phase != "ready" {
            None
        } else {
            g.ready_file.clone()
        }
    };
    let Some(file) = ready_file.filter(|p| p.exists()) else {
        return Err("安装包还没有下载完成".to_string());
    };

    launch_helper(&file).await?;
    set_state(
        Some(app),
        |s| s.phase = "installing".to_string(),
        true,
    );
    log("info", "[Update] 安装助手已启动，应用即将退出");

    let app_exit = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        app_exit.cleanup_before_exit();
        app_exit.exit(0);
    });

    Ok(json!({ "quitting": true }))
}
