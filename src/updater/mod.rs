pub mod installer;

use crate::logging::log;
use crate::net::http_request;
use crate::types::{UpdateAsset, UpdateCheckResult, UpdateProgress};
use regex::Regex;
use serde::Deserialize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use tokio::sync::broadcast;

pub const UPDATE_REPO: &str = "elvin-li/kiro-manager-lite";

fn latest_api_url() -> String {
    format!("https://api.github.com/repos/{UPDATE_REPO}/releases/latest")
}

fn latest_page_url() -> String {
    format!("https://github.com/{UPDATE_REPO}/releases/latest")
}

fn releases_page_url() -> String {
    format!("https://github.com/{UPDATE_REPO}/releases")
}

fn download_prefix() -> String {
    format!("https://github.com/{UPDATE_REPO}/releases/download/")
}

const API_ATTEMPTS: usize = 2;

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: Option<String>,
    size: Option<u64>,
    browser_download_url: Option<String>,
    digest: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: Option<String>,
    name: Option<String>,
    body: Option<String>,
    published_at: Option<String>,
    assets: Option<Vec<GithubAsset>>,
}

static LAST_API_RESULT: OnceLock<Mutex<Option<UpdateCheckResult>>> = OnceLock::new();
static IN_FLIGHT: OnceLock<Mutex<Option<broadcast::Sender<Result<UpdateCheckResult, String>>>>> =
    OnceLock::new();

fn last_api_slot() -> &'static Mutex<Option<UpdateCheckResult>> {
    LAST_API_RESULT.get_or_init(|| Mutex::new(None))
}

fn in_flight_slot() -> &'static Mutex<Option<broadcast::Sender<Result<UpdateCheckResult, String>>>> {
    IN_FLIGHT.get_or_init(|| Mutex::new(None))
}

fn asset_suffix() -> Option<&'static str> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Some("-mac-arm64.pkg")
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        Some("-mac-x64.pkg")
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some("-win-x64-setup.exe")
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some("-linux-x86_64.AppImage")
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64")
    )))]
    {
        None
    }
}

fn pick_asset(release: &GithubRelease, latest: &str) -> Option<UpdateAsset> {
    let suffix = asset_suffix()?;
    let expected = format!("kiro-account-lite-{latest}{suffix}");
    let prefix = download_prefix();
    static SHA_RE: OnceLock<Regex> = OnceLock::new();
    let sha_re = SHA_RE.get_or_init(|| Regex::new(r"(?i)^sha256:([0-9a-f]{64})$").unwrap());

    let asset = release
        .assets
        .as_ref()?
        .iter()
        .find(|item| item.name.as_deref() == Some(&expected))?;

    let name = asset.name.as_deref()?.to_string();
    let url = asset.browser_download_url.as_deref()?.to_string();
    let size = asset.size.filter(|&s| s > 0)?;
    if !url.starts_with(&prefix) {
        return None;
    }
    let digest = asset.digest.as_deref().unwrap_or("");
    let caps = sha_re.captures(digest)?;
    let sha256 = caps.get(1)?.as_str().to_ascii_lowercase();

    Some(UpdateAsset {
        name,
        url,
        size,
        sha256,
    })
}

pub fn normalize_version(raw: &str) -> String {
    static PREFIX_RE: OnceLock<Regex> = OnceLock::new();
    let re = PREFIX_RE.get_or_init(|| Regex::new(r"(?i)^(v|version|release)[-_\s]*").unwrap());
    re.replace(raw.trim(), "").into_owned()
}

/// 语义化版本比较，返回 -1 / 0 / 1
pub fn compare_versions(a: &str, b: &str) -> i32 {
    fn split(v: &str) -> (Vec<u64>, String) {
        let norm = normalize_version(v);
        let mut parts = norm.splitn(2, '-');
        let core = parts.next().unwrap_or("");
        let pre = parts.next().unwrap_or("").to_string();
        let nums = core
            .split('.')
            .map(|n| n.parse::<u64>().unwrap_or(0))
            .collect();
        (nums, pre)
    }

    let (left_nums, left_pre) = split(a);
    let (right_nums, right_pre) = split(b);
    let len = left_nums.len().max(right_nums.len());
    for i in 0..len {
        let l = left_nums.get(i).copied().unwrap_or(0);
        let r = right_nums.get(i).copied().unwrap_or(0);
        if l != r {
            return if l > r { 1 } else { -1 };
        }
    }
    if left_pre == right_pre {
        return 0;
    }
    if left_pre.is_empty() {
        return 1;
    }
    if right_pre.is_empty() {
        return -1;
    }
    if left_pre > right_pre {
        1
    } else {
        -1
    }
}

fn result_of(current: &str, latest: &str, release: Option<&GithubRelease>) -> UpdateCheckResult {
    UpdateCheckResult {
        current: current.to_string(),
        latest: latest.to_string(),
        has_update: compare_versions(latest, current) > 0,
        release_url: releases_page_url(),
        name: release
            .and_then(|r| r.name.as_deref().or(r.tag_name.as_deref()))
            .filter(|s| !s.is_empty())
            .unwrap_or(latest)
            .to_string(),
        notes: release
            .and_then(|r| r.body.as_deref())
            .unwrap_or("")
            .trim()
            .to_string(),
        published_at: release
            .and_then(|r| r.published_at.as_deref())
            .unwrap_or("")
            .to_string(),
        asset: None,
    }
}

fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
}

fn is_retryable_transport(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    [
        "fetch failed",
        "abort",
        "timeout",
        "timed out",
        "econn",
        "enotfound",
        "eai_again",
        "socket",
        "network",
        "tls",
        "dns",
        "connection",
        "reset",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn friendly_network_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("timeout") || lower.contains("timed out") || lower.contains("abort") {
        return "连接 GitHub 超时，请检查网络或代理设置后重试".to_string();
    }
    if is_retryable_transport(raw) {
        return "无法连接 GitHub，请检查网络或代理设置".to_string();
    }
    if raw.trim().is_empty() {
        "检查更新失败，请稍后重试".to_string()
    } else {
        raw.to_string()
    }
}

struct SourceError {
    message: String,
    retryable: bool,
    allow_fallback: bool,
}

async fn check_via_api(current: &str) -> Result<UpdateCheckResult, SourceError> {
    let ua = format!("kiro-manager-lite/{current}");
    let headers = [
        ("Accept", "application/vnd.github+json"),
        ("X-GitHub-Api-Version", "2022-11-28"),
        ("User-Agent", ua.as_str()),
    ];
    let res = http_request(&latest_api_url(), "GET", &headers, None, Some(10_000))
        .await
        .map_err(|e| SourceError {
            retryable: is_retryable_transport(&e),
            message: e,
            allow_fallback: true,
        })?;

    if !res.ok {
        if res.status == 404 {
            return Err(SourceError {
                message: "仓库还没有发布任何版本".to_string(),
                retryable: false,
                allow_fallback: false,
            });
        }
        if res.status == 403 {
            return Err(SourceError {
                message: "GitHub 接口访问频率受限".to_string(),
                retryable: false,
                allow_fallback: true,
            });
        }
        return Err(SourceError {
            message: format!("GitHub 接口返回 {}", res.status),
            retryable: is_retryable_status(res.status),
            allow_fallback: true,
        });
    }

    let release: GithubRelease = res.json().map_err(|e| SourceError {
        message: format!("解析 GitHub API 响应失败：{e}"),
        retryable: false,
        allow_fallback: true,
    })?;
    let latest = normalize_version(release.tag_name.as_deref().unwrap_or(""));
    if latest.is_empty() {
        return Err(SourceError {
            message: "未能解析 GitHub API 返回的版本号".to_string(),
            retryable: false,
            allow_fallback: true,
        });
    }

    let mut result = result_of(current, &latest, Some(&release));
    result.asset = pick_asset(&release, &latest);
    *last_api_slot().lock().unwrap() = Some(result.clone());
    Ok(result)
}

async fn check_via_release_page(current: &str) -> Result<UpdateCheckResult, String> {
    let ua = format!("kiro-manager-lite/{current}");
    let headers = [("Accept", "text/html"), ("User-Agent", ua.as_str())];
    let res = http_request(&latest_page_url(), "GET", &headers, None, Some(12_000)).await?;
    if !res.ok {
        if res.status == 404 {
            return Err("仓库还没有发布任何版本".to_string());
        }
        return Err(format!("GitHub Releases 页面返回 {}", res.status));
    }

    let mut tag = String::new();
    if let Ok(parsed) = url::Url::parse(&res.url) {
        if let Some(pos) = parsed.path().find("/releases/tag/") {
            let rest = &parsed.path()[pos + "/releases/tag/".len()..];
            let seg = rest.split('/').next().unwrap_or("");
            tag = seg.to_string();
        }
    }
    let latest = normalize_version(&tag);
    if latest.is_empty() {
        return Err("未能从 GitHub Releases 页面识别最新版本".to_string());
    }
    let dummy = GithubRelease {
        tag_name: Some(tag),
        name: None,
        body: None,
        published_at: None,
        assets: None,
    };
    Ok(result_of(current, &latest, Some(&dummy)))
}

async fn run_check() -> Result<UpdateCheckResult, String> {
    let current = env!("CARGO_PKG_VERSION");
    let mut last_api_err = String::new();

    for attempt in 1..=API_ATTEMPTS {
        match check_via_api(current).await {
            Ok(res) => return Ok(res),
            Err(err) => {
                last_api_err = err.message.clone();
                if !err.allow_fallback {
                    return Err(err.message);
                }
                log(
                    "warn",
                    &format!(
                        "[Updater] GitHub API 第 {attempt}/{API_ATTEMPTS} 次失败：{}",
                        err.message
                    ),
                );
                if !err.retryable || attempt == API_ATTEMPTS {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(600)).await;
            }
        }
    }

    log("warn", "[Updater] 切换到 GitHub Releases 页面兜底检查");
    match check_via_release_page(current).await {
        Ok(res) => Ok(res),
        Err(fallback_err) => {
            log(
                "warn",
                &format!("[Updater] Releases 页面兜底失败：{fallback_err}"),
            );
            if is_retryable_transport(&fallback_err) {
                Err(friendly_network_error(&fallback_err))
            } else if !fallback_err.is_empty() {
                Err(fallback_err)
            } else {
                Err(friendly_network_error(&last_api_err))
            }
        }
    }
}

/// 检查更新（单飞去重：并发触发共享同一组远端请求）
pub async fn check_for_update() -> Result<UpdateCheckResult, String> {
    let maybe_rx = {
        let mut guard = in_flight_slot().lock().unwrap();
        if let Some(ref tx) = *guard {
            Some(tx.subscribe())
        } else {
            let (tx, _) = broadcast::channel(1);
            *guard = Some(tx);
            None
        }
    };

    if let Some(mut rx) = maybe_rx {
        return rx
            .recv()
            .await
            .map_err(|e| format!("更新检查任务中断：{e}"))?;
    }

    let result = run_check().await;
    let tx_opt = in_flight_slot().lock().unwrap().take();
    if let Some(tx) = tx_opt {
        let _ = tx.send(result.clone());
    }
    result
}

/// 应用内更新要用的安装包信息（只认 API 结果，拿不到缓存时现查一次 API）
pub async fn resolve_update_asset(version: &str) -> Result<UpdateAsset, String> {
    let cached = {
        let g = last_api_slot().lock().unwrap();
        g.as_ref().filter(|r| r.latest == version).cloned()
    };

    let result = match cached {
        Some(r) => r,
        None => check_via_api(env!("CARGO_PKG_VERSION"))
            .await
            .map_err(|e| friendly_network_error(&e.message))?,
    };

    if result.latest != version {
        return Err(format!(
            "最新版本已变为 v{}，请重新检查更新",
            result.latest
        ));
    }
    if !result.has_update {
        return Err("当前已是最新版本".to_string());
    }
    result
        .asset
        .ok_or_else(|| "这个版本没有当前系统可用的安装包，请前往 GitHub 手动下载".to_string())
}

// ============ 更新进度事件单调顺序保护 ============

#[derive(Debug, Clone, Default)]
struct ProgressWatermark {
    seq: u64,
    phase: String,
    version: String,
    received: u64,
    last: Option<UpdateProgress>,
}

static PROGRESS_SEQ: AtomicU64 = AtomicU64::new(0);
static PROGRESS_WATERMARK: OnceLock<Mutex<ProgressWatermark>> = OnceLock::new();

fn progress_watermark() -> &'static Mutex<ProgressWatermark> {
    PROGRESS_WATERMARK.get_or_init(|| Mutex::new(ProgressWatermark::default()))
}

/// 更新阶段的单调优先级（越高越靠后）
pub fn phase_rank(phase: &str) -> u8 {
    match phase {
        "idle" => 0,
        "checking" => 1,
        "downloading" => 2,
        "verifying" => 3,
        "ready" => 4,
        "installing" => 5,
        "error" | "canceled" => 6,
        _ => 0,
    }
}

fn is_terminal_phase(phase: &str) -> bool {
    matches!(phase, "error" | "canceled" | "installing")
}

/// 开启一轮新的下载进度序列，旧序列的延迟事件将被丢弃
pub fn begin_update_progress_sequence() -> u64 {
    let seq = PROGRESS_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let mut g = progress_watermark().lock().unwrap();
    *g = ProgressWatermark {
        seq,
        ..ProgressWatermark::default()
    };
    seq
}

/// 获取当前活跃的更新进度序列号
pub fn current_update_progress_sequence() -> u64 {
    PROGRESS_SEQ.load(Ordering::SeqCst)
}

/// 校验带序列号的进度事件是否单调有效；过期/倒退事件返回 `false`
pub fn accept_update_progress(seq: u64, progress: &UpdateProgress) -> bool {
    let mut g = progress_watermark().lock().unwrap();
    if seq < g.seq {
        return false;
    }
    if seq > g.seq {
        PROGRESS_SEQ.store(seq, Ordering::SeqCst);
        *g = ProgressWatermark {
            seq,
            phase: progress.phase.clone(),
            version: progress.version.clone(),
            received: progress.received,
            last: Some(progress.clone()),
        };
        return true;
    }

    if g.last.is_none() {
        g.phase = progress.phase.clone();
        g.version = progress.version.clone();
        g.received = progress.received;
        g.last = Some(progress.clone());
        return true;
    }

    let cur_rank = phase_rank(&g.phase);
    let next_rank = phase_rank(&progress.phase);
    if next_rank < cur_rank {
        return false;
    }
    if is_terminal_phase(&g.phase) && g.phase != progress.phase {
        return false;
    }
    if progress.phase == "downloading"
        && g.phase == "downloading"
        && progress.version == g.version
        && progress.received < g.received
    {
        return false;
    }

    g.phase = progress.phase.clone();
    g.version = progress.version.clone();
    g.received = progress.received;
    g.last = Some(progress.clone());
    true
}

/// 无显式序列号时的阶段/字节单调检查；允许从终态或新版本开启下一轮下载
pub fn accept_update_progress_event(progress: &UpdateProgress) -> bool {
    let mut g = progress_watermark().lock().unwrap();
    let Some(ref last) = g.last else {
        g.phase = progress.phase.clone();
        g.version = progress.version.clone();
        g.received = progress.received;
        g.last = Some(progress.clone());
        return true;
    };

    let starting_new_download = progress.phase == "downloading"
        && (is_terminal_phase(&last.phase)
            || last.phase == "idle"
            || (!progress.version.is_empty() && progress.version != last.version));
    if starting_new_download {
        let next_seq = PROGRESS_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
        *g = ProgressWatermark {
            seq: next_seq,
            phase: progress.phase.clone(),
            version: progress.version.clone(),
            received: progress.received,
            last: Some(progress.clone()),
        };
        return true;
    }

    let cur_rank = phase_rank(&g.phase);
    let next_rank = phase_rank(&progress.phase);
    if next_rank < cur_rank {
        return false;
    }
    if is_terminal_phase(&g.phase) && g.phase != progress.phase {
        return false;
    }
    if progress.phase == "downloading"
        && g.phase == "downloading"
        && progress.received < g.received
    {
        return false;
    }

    g.phase = progress.phase.clone();
    g.version = progress.version.clone();
    g.received = progress.received;
    g.last = Some(progress.clone());
    true
}

/// 仅当进度事件未被判定为陈旧/乱序时记录并返回其副本
pub fn record_update_progress(progress: &UpdateProgress) -> Option<UpdateProgress> {
    if accept_update_progress_event(progress) {
        Some(progress.clone())
    } else {
        None
    }
}

/// 读取最近一次被接受的进度事件
pub fn last_accepted_update_progress() -> Option<UpdateProgress> {
    progress_watermark().lock().unwrap().last.clone()
}

/// 重置单调进度保护状态（供测试或主动复位使用）
pub fn reset_update_progress_guard() {
    PROGRESS_SEQ.store(0, Ordering::SeqCst);
    *progress_watermark().lock().unwrap() = ProgressWatermark::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_progress(phase: &str, version: &str, received: u64) -> UpdateProgress {
        UpdateProgress {
            phase: phase.to_string(),
            version: version.to_string(),
            file_name: "app.pkg".to_string(),
            received,
            total: 100,
            speed: 0.0,
            error: None,
            expected_sha256: None,
            actual_sha256: None,
        }
    }

    #[test]
    fn progress_guard_rejects_stale_and_out_of_order_events() {
        reset_update_progress_guard();
        let seq1 = begin_update_progress_sequence();
        assert!(accept_update_progress(seq1, &mk_progress("downloading", "1.0.55", 20)));
        assert!(accept_update_progress(seq1, &mk_progress("downloading", "1.0.55", 60)));
        // Backward bytes rejected
        assert!(!accept_update_progress(seq1, &mk_progress("downloading", "1.0.55", 40)));
        // Phase advance accepted
        assert!(accept_update_progress(seq1, &mk_progress("verifying", "1.0.55", 100)));
        // Late downloading event after verifying rejected
        assert!(!accept_update_progress(seq1, &mk_progress("downloading", "1.0.55", 90)));
        assert!(accept_update_progress(seq1, &mk_progress("ready", "1.0.55", 100)));
        assert!(accept_update_progress(seq1, &mk_progress("installing", "1.0.55", 100)));
        assert!(!accept_update_progress(seq1, &mk_progress("ready", "1.0.55", 100)));

        // New sequence supersedes old sequence
        let seq2 = begin_update_progress_sequence();
        assert!(accept_update_progress(seq2, &mk_progress("downloading", "1.0.56", 5)));
        assert!(!accept_update_progress(seq1, &mk_progress("ready", "1.0.55", 100)));
    }
}
