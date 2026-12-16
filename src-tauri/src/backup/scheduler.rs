// 备份计划：按设置周期静默导出全部数据到备份目录，只保留最新 N 份
use crate::backup::build_backup;
use crate::logging::log;
use crate::store::aux::{clear_aux_store, read_aux_field, set_aux_field};
use crate::store::{ensure_backup_dir, get_backup_dir, get_settings};
use crate::types::{next_backup_at, normalize_backup_cycle, normalize_backup_keep, BackupScheduleStatus};
use crate::utils::now_ms;
use chrono::{Local, TimeZone};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, Emitter};
use tokio::sync::Notify;

const AUTO_PREFIX: &str = "auto-";
const BACKUP_STATE_STORE: &str = "kiro-backup-state";
const MAX_WAIT_MS: i64 = 6 * 60 * 60 * 1000;

static RUNNING: AtomicBool = AtomicBool::new(false);
static SCHEDULE_GEN: AtomicU64 = AtomicU64::new(0);
static STOPPED: AtomicBool = AtomicBool::new(false);
static APP_HANDLE: OnceLock<Mutex<Option<AppHandle>>> = OnceLock::new();
static WAKEUP: OnceLock<Notify> = OnceLock::new();
static LOOP_STARTED: AtomicBool = AtomicBool::new(false);

fn app_slot() -> &'static Mutex<Option<AppHandle>> {
    APP_HANDLE.get_or_init(|| Mutex::new(None))
}

fn wakeup() -> &'static Notify {
    WAKEUP.get_or_init(Notify::new)
}

fn read_last_at() -> Option<i64> {
    read_aux_field::<i64>(BACKUP_STATE_STORE, "lastAt")
}

fn read_last_error() -> Option<String> {
    read_aux_field::<String>(BACKUP_STATE_STORE, "lastError")
}

fn read_anchor() -> Option<i64> {
    read_aux_field::<i64>(BACKUP_STATE_STORE, "anchor")
}

fn anchor() -> i64 {
    let a = read_last_at().unwrap_or(0).max(read_anchor().unwrap_or(0));
    if a > 0 {
        a
    } else {
        now_ms()
    }
}

fn compute_next() -> Option<i64> {
    let settings = get_settings();
    if !settings.backup_enabled {
        return None;
    }
    Some(next_backup_at(
        &normalize_backup_cycle(&settings.backup_cycle),
        anchor(),
    ))
}

async fn auto_files() -> Vec<String> {
    let dir = get_backup_dir();
    let Ok(mut rd) = tokio::fs::read_dir(&dir).await else {
        return Vec::new();
    };
    let mut files = Vec::new();
    while let Ok(Some(entry)) = rd.next_entry().await {
        if let Ok(name) = entry.file_name().into_string() {
            if name.starts_with(AUTO_PREFIX) && name.ends_with(".json") {
                files.push(name);
            }
        }
    }
    files.sort();
    files
}

pub async fn backup_status() -> BackupScheduleStatus {
    BackupScheduleStatus {
        last_at: read_last_at(),
        last_error: read_last_error(),
        next_at: compute_next(),
        count: auto_files().await.len(),
    }
}

async fn notify_status() {
    let app = app_slot().lock().unwrap().clone();
    if let Some(app_handle) = app {
        let status = backup_status().await;
        let _ = app_handle.emit("backup:status", status);
    }
}

fn stamp(at_ms: i64) -> String {
    Local
        .timestamp_millis_opt(at_ms)
        .single()
        .unwrap_or_else(Local::now)
        .format("%Y%m%d-%H%M%S")
        .to_string()
}

async fn prune(keep: usize) {
    let files = auto_files().await;
    let remove_count = files.len().saturating_sub(keep);
    let dir = get_backup_dir();
    for name in files.into_iter().take(remove_count) {
        let _ = tokio::fs::remove_file(dir.join(name)).await;
    }
}

/// 立即执行一次备份（计划到点或手动点击「立即备份」）
pub async fn run_backup_now() -> BackupScheduleStatus {
    if RUNNING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return backup_status().await;
    }

    let at = now_ms();
    let dir = get_backup_dir();
    let file_name = format!("{AUTO_PREFIX}kiro-manager-lite-{}.json", stamp(at));
    let file_path = dir.join(&file_name);

    let result: Result<u64, String> = async {
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| e.to_string())?;
        let data = tokio::task::spawn_blocking(build_backup)
            .await
            .map_err(|e| e.to_string())?;
        tokio::fs::write(&file_path, data.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let keep = normalize_backup_keep(get_settings().backup_keep);
        prune(keep).await;
        let meta = tokio::fs::metadata(&file_path)
            .await
            .map_err(|e| e.to_string())?;
        Ok(meta.len())
    }
    .await;

    match result {
        Ok(size_bytes) => {
            set_aux_field(BACKUP_STATE_STORE, "lastAt", &at);
            set_aux_field(BACKUP_STATE_STORE, "lastError", &Option::<String>::None);
            let kb = (size_bytes as f64) / 1024.0;
            log(
                "info",
                &format!("[Backup] 自动备份完成：{file_name}（{kb:.0} KB）"),
            );
        }
        Err(err) => {
            set_aux_field(BACKUP_STATE_STORE, "lastAt", &at);
            set_aux_field(BACKUP_STATE_STORE, "lastError", &Some(err.clone()));
            log("warn", &format!("[Backup] 自动备份失败：{err}"));
        }
    }

    RUNNING.store(false, Ordering::SeqCst);
    SCHEDULE_GEN.fetch_add(1, Ordering::SeqCst);
    wakeup().notify_one();
    notify_status().await;
    backup_status().await
}

fn ensure_scheduler_loop() {
    if LOOP_STARTED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    tauri::async_runtime::spawn(async {
        loop {
            if STOPPED.load(Ordering::SeqCst) {
                wakeup().notified().await;
                continue;
            }
            let gen_before = SCHEDULE_GEN.load(Ordering::SeqCst);
            let Some(next_at) = compute_next() else {
                wakeup().notified().await;
                continue;
            };
            let wait_ms = next_at - now_ms();
            let sleep_ms = if wait_ms <= 0 {
                1_000
            } else {
                wait_ms.min(MAX_WAIT_MS) as u64
            };
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_millis(sleep_ms)) => {
                    if STOPPED.load(Ordering::SeqCst) {
                        continue;
                    }
                    if SCHEDULE_GEN.load(Ordering::SeqCst) != gen_before {
                        continue;
                    }
                    if now_ms() >= next_at {
                        let _ = run_backup_now().await;
                    }
                }
                _ = wakeup().notified() => {}
            }
        }
    });
}

/// 备份设置变更：从当前时刻重新起算并重新排程
pub fn on_backup_settings_changed() {
    set_aux_field(BACKUP_STATE_STORE, "anchor", &Some(now_ms()));
    SCHEDULE_GEN.fetch_add(1, Ordering::SeqCst);
    wakeup().notify_one();
    tauri::async_runtime::spawn(async {
        notify_status().await;
    });
}

/// 启动自动备份调度器
pub fn init_backup_scheduler(app: AppHandle) {
    *app_slot().lock().unwrap() = Some(app);
    STOPPED.store(false, Ordering::SeqCst);
    ensure_backup_dir();
    if read_anchor().is_none() {
        set_aux_field(BACKUP_STATE_STORE, "anchor", &Some(now_ms()));
    }
    ensure_scheduler_loop();
    SCHEDULE_GEN.fetch_add(1, Ordering::SeqCst);
    wakeup().notify_one();
}

/// 停止自动备份调度器
pub fn stop_backup_scheduler() {
    STOPPED.store(true, Ordering::SeqCst);
    SCHEDULE_GEN.fetch_add(1, Ordering::SeqCst);
    wakeup().notify_one();
}

/// 清除全部数据时调用：停止调度器并清空上次备份状态
pub fn clear_backup_state() {
    stop_backup_scheduler();
    clear_aux_store(BACKUP_STATE_STORE);
}
