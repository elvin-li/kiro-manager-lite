use crate::kiro::settings::kiro_user_data_dir;
use crate::logging::log;
use crate::utils::write_file_atomic;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use tokio_util::sync::CancellationToken;

const TOUCH_DELAYS_MS: &[u64] = &[1000, 3000, 5000, 7000, 10000];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct KiroProfile {
    arn: String,
    name: String,
}

static PENDING_TOKEN: OnceLock<Mutex<Option<CancellationToken>>> = OnceLock::new();

fn pending_lock() -> &'static Mutex<Option<CancellationToken>> {
    PENDING_TOKEN.get_or_init(|| Mutex::new(None))
}

fn profile_path() -> PathBuf {
    kiro_user_data_dir()
        .join("User")
        .join("globalStorage")
        .join("kiro.kiroagent")
        .join("profile.json")
}

fn read_profile(file: &PathBuf) -> Option<KiroProfile> {
    let raw = std::fs::read_to_string(file).ok()?;
    let parsed: KiroProfile = serde_json::from_str(&raw).ok()?;
    if parsed.arn.is_empty() || parsed.name.is_empty() {
        None
    } else {
        Some(parsed)
    }
}

async fn touch_profile(profile_arn: Option<&str>, provider: &str) {
    let file = profile_path();
    let existing = if file.exists() {
        read_profile(&file)
    } else {
        None
    };
    let arn = profile_arn
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| existing.as_ref().map(|p| p.arn.clone()));
    let Some(arn) = arn else {
        return;
    };
    let name = match (&existing, profile_arn) {
        (Some(ex), None) => ex.name.clone(),
        _ => provider.to_string(),
    };
    let profile = KiroProfile { arn, name };
    let Ok(mut json) = serde_json::to_string_pretty(&profile) else {
        return;
    };
    json.push('\n');
    match write_file_atomic(&file, json.as_bytes(), None).await {
        Ok(()) => log(
            "debug",
            &format!(
                "[KiroProfile] 已重写 profile.json 触发 IDE 刷新用量（{}）",
                profile.name
            ),
        ),
        Err(e) => log("warn", &format!("[KiroProfile] 重写 profile.json 失败：{e}")),
    }
}

pub fn schedule_ide_usage_refresh(profile_arn: Option<String>, provider: String) {
    let cancel = CancellationToken::new();
    {
        let mut g = pending_lock().lock().unwrap();
        if let Some(prev) = g.take() {
            prev.cancel();
        }
        *g = Some(cancel.clone());
    }

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            let mut prev_ms = 0u64;
            for &delay_ms in TOUCH_DELAYS_MS {
                let delta = delay_ms.saturating_sub(prev_ms);
                prev_ms = delay_ms;
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(delta)) => {}
                }
                touch_profile(profile_arn.as_deref(), &provider).await;
            }
        });
    }
}
