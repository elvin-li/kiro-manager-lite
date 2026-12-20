use crate::logging::log;
use crate::store::aux::{
    is_aux_corrupted, mark_aux_corrupted, read_aux_checked, write_aux_value_result, AuxReadResult,
};
use crate::store::take_legacy_proxy_usage;
use crate::types::{ProxyAccountUsage, ProxyKeyUsage};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

const FLUSH_DELAY_MS: u64 = 1_500;
const USAGE_STORE_NAME: &str = "kiro-proxy-usage";

struct UsageCache {
    accounts: Vec<ProxyAccountUsage>,
    keys: HashMap<String, ProxyKeyUsage>,
}

#[derive(Default)]
struct UsageRuntime {
    cache: Option<UsageCache>,
    scheduled: bool,
    generation: u64,
    corrupt_locked: bool,
    dirty: bool,
    revision: u64,
    persisted_revision: u64,
    last_flush_error: Option<String>,
}

static STATE: OnceLock<Mutex<UsageRuntime>> = OnceLock::new();
static USAGE_FLUSH_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static USAGE_RETRY_DELAY_MS: AtomicU64 = AtomicU64::new(3_000);

// 锁顺序约定：始终先获取 USAGE_FLUSH_LOCK，再获取 runtime()。
fn flush_lock() -> &'static Mutex<()> {
    USAGE_FLUSH_LOCK.get_or_init(|| Mutex::new(()))
}

fn runtime() -> &'static Mutex<UsageRuntime> {
    STATE.get_or_init(|| Mutex::new(UsageRuntime::default()))
}

fn load_from_disk() -> (Vec<ProxyAccountUsage>, HashMap<String, ProxyKeyUsage>, bool) {
    match read_aux_checked(USAGE_STORE_NAME) {
        AuxReadResult::Corrupt(err) => {
            log(
                "error",
                &format!("[UsageStore] {USAGE_STORE_NAME} 已损坏，已锁定只读防止覆盖：{err}"),
            );
            (Vec::new(), HashMap::new(), true)
        }
        AuxReadResult::Missing => {
            let (legacy_accounts, legacy_keys) = take_legacy_proxy_usage();
            let initial = json!({
                "accounts": legacy_accounts,
                "keys": legacy_keys,
                "migrated": true,
            });
            if let Err(e) = write_aux_value_result(USAGE_STORE_NAME, &initial) {
                log(
                    "warn",
                    &format!("[UsageStore] 写入初始 {USAGE_STORE_NAME} 失败：{e}"),
                );
            }
            (legacy_accounts, legacy_keys, false)
        }
        AuxReadResult::Ok(root) => {
            let has_accounts = root.get("accounts").is_some_and(|v| !v.is_null());
            let has_keys = root.get("keys").is_some_and(|v| !v.is_null());
            let accounts = match root.get("accounts") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => match serde_json::from_value::<Vec<ProxyAccountUsage>>(v.clone()) {
                    Ok(list) => list,
                    Err(err) => {
                        log(
                            "error",
                            &format!(
                                "[UsageStore] {USAGE_STORE_NAME}.accounts 解析失败，已锁定只读防止覆盖：{err}"
                            ),
                        );
                        mark_aux_corrupted(USAGE_STORE_NAME);
                        return (Vec::new(), HashMap::new(), true);
                    }
                },
            };
            let keys = match root.get("keys") {
                None | Some(Value::Null) => HashMap::new(),
                Some(v) => {
                    match serde_json::from_value::<HashMap<String, ProxyKeyUsage>>(v.clone()) {
                        Ok(map) => map,
                        Err(err) => {
                            log(
                                "error",
                                &format!(
                                    "[UsageStore] {USAGE_STORE_NAME}.keys 解析失败，已锁定只读防止覆盖：{err}"
                                ),
                            );
                            mark_aux_corrupted(USAGE_STORE_NAME);
                            return (Vec::new(), HashMap::new(), true);
                        }
                    }
                }
            };

            let migrated = root
                .get("migrated")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            if !migrated && !has_accounts && !has_keys {
                let (legacy_accounts, legacy_keys) = take_legacy_proxy_usage();
                let initial = json!({
                    "accounts": legacy_accounts,
                    "keys": legacy_keys,
                    "migrated": true,
                });
                if let Err(e) = write_aux_value_result(USAGE_STORE_NAME, &initial) {
                    log(
                        "warn",
                        &format!("[UsageStore] 迁移写入 {USAGE_STORE_NAME} 失败：{e}"),
                    );
                }
                return (legacy_accounts, legacy_keys, false);
            }

            (accounts, keys, false)
        }
    }
}

fn ensure_loaded_locked(g: &mut UsageRuntime) {
    if g.cache.is_some() {
        return;
    }
    let (accounts, keys, corrupt_locked) = load_from_disk();
    g.corrupt_locked = corrupt_locked;
    g.cache = Some(UsageCache { accounts, keys });
}

pub fn account_usage() -> Vec<ProxyAccountUsage> {
    let mut g = runtime().lock().unwrap_or_else(|e| e.into_inner());
    ensure_loaded_locked(&mut g);
    g.cache.as_ref().unwrap().accounts.clone()
}

pub fn with_account_usage<R>(f: impl FnOnce(&mut Vec<ProxyAccountUsage>) -> R) -> R {
    let mut g = runtime().lock().unwrap_or_else(|e| e.into_inner());
    ensure_loaded_locked(&mut g);
    let ret = f(&mut g.cache.as_mut().unwrap().accounts);
    if !g.corrupt_locked {
        g.revision = g.revision.wrapping_add(1);
        g.dirty = true;
    }
    ret
}

pub fn key_usage() -> HashMap<String, ProxyKeyUsage> {
    let mut g = runtime().lock().unwrap_or_else(|e| e.into_inner());
    ensure_loaded_locked(&mut g);
    g.cache.as_ref().unwrap().keys.clone()
}

pub fn with_key_usage<R>(f: impl FnOnce(&mut HashMap<String, ProxyKeyUsage>) -> R) -> R {
    let mut g = runtime().lock().unwrap_or_else(|e| e.into_inner());
    ensure_loaded_locked(&mut g);
    let ret = f(&mut g.cache.as_mut().unwrap().keys);
    if !g.corrupt_locked {
        g.revision = g.revision.wrapping_add(1);
        g.dirty = true;
    }
    ret
}

pub fn clear_account_usage() {
    {
        let mut g = runtime().lock().unwrap_or_else(|e| e.into_inner());
        ensure_loaded_locked(&mut g);
        if g.corrupt_locked {
            return;
        }
        g.cache.as_mut().unwrap().accounts.clear();
        g.revision = g.revision.wrapping_add(1);
        g.dirty = true;
    }
    flush_usage();
}

pub fn is_usage_corrupt_locked() -> bool {
    let g = runtime().lock().unwrap_or_else(|e| e.into_inner());
    g.corrupt_locked || is_aux_corrupted(USAGE_STORE_NAME)
}

pub fn is_usage_dirty() -> bool {
    let g = runtime().lock().unwrap_or_else(|e| e.into_inner());
    g.dirty
}

pub fn last_usage_flush_error() -> Option<String> {
    let g = runtime().lock().unwrap_or_else(|e| e.into_inner());
    g.last_flush_error.clone()
}

pub fn flush_usage_result() -> Result<(), String> {
    let mut retry_delay: Option<u64> = None;
    let result = {
        let _flush_guard = flush_lock().lock().unwrap_or_else(|e| e.into_inner());
        let (flush_gen, target_revision, payload): (u64, u64, Value) = {
            let mut g = runtime().lock().unwrap_or_else(|e| e.into_inner());
            g.scheduled = false;
            g.generation = g.generation.wrapping_add(1);
            let flush_gen = g.generation;
            if g.corrupt_locked || is_aux_corrupted(USAGE_STORE_NAME) {
                let msg = format!("{USAGE_STORE_NAME} 处于损坏锁定状态，拒绝写回磁盘");
                log("warn", &format!("[UsageStore] {msg}"));
                return Err(msg);
            }
            let Some(c) = g.cache.as_ref() else {
                g.dirty = false;
                g.last_flush_error = None;
                return Ok(());
            };
            if !g.dirty && g.revision == g.persisted_revision {
                return Ok(());
            }
            let val = json!({
                "accounts": c.accounts,
                "keys": c.keys,
                "migrated": true,
            });
            (flush_gen, g.revision, val)
        };

        match write_aux_value_result(USAGE_STORE_NAME, &payload) {
            Ok(()) => {
                let mut g = runtime().lock().unwrap_or_else(|e| e.into_inner());
                if g.generation == flush_gen {
                    g.persisted_revision = g.persisted_revision.max(target_revision);
                    if g.revision <= g.persisted_revision {
                        g.dirty = false;
                    } else if !g.scheduled {
                        retry_delay = Some(FLUSH_DELAY_MS);
                    }
                    g.last_flush_error = None;
                }
                Ok(())
            }
            Err(err) => {
                let mut g = runtime().lock().unwrap_or_else(|e| e.into_inner());
                if g.generation == flush_gen {
                    g.dirty = true;
                    g.last_flush_error = Some(err.clone());
                    retry_delay = Some(USAGE_RETRY_DELAY_MS.load(Ordering::Relaxed));
                }
                log(
                    "warn",
                    &format!("[UsageStore] 写回 {USAGE_STORE_NAME} 失败：{err}"),
                );
                Err(err)
            }
        }
    };

    if let Some(delay_ms) = retry_delay {
        schedule_usage_flush_after(delay_ms);
    }
    result
}

pub fn flush_usage() {
    let _ = flush_usage_result();
}

fn schedule_usage_flush_after(delay_ms: u64) {
    let generation = {
        let mut g = runtime().lock().unwrap_or_else(|e| e.into_inner());
        if g.corrupt_locked || is_aux_corrupted(USAGE_STORE_NAME) || g.scheduled {
            return;
        }
        g.scheduled = true;
        g.generation
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            let should_flush = {
                let mut g = runtime().lock().unwrap_or_else(|e| e.into_inner());
                if g.scheduled && g.generation == generation {
                    g.scheduled = false;
                    true
                } else {
                    false
                }
            };
            if should_flush {
                let _ = tokio::task::spawn_blocking(|| {
                    let _ = flush_usage_result();
                })
                .await;
            }
        });
    } else {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            let should_flush = {
                let mut g = runtime().lock().unwrap_or_else(|e| e.into_inner());
                if g.scheduled && g.generation == generation {
                    g.scheduled = false;
                    true
                } else {
                    false
                }
            };
            if should_flush {
                let _ = flush_usage_result();
            }
        });
    }
}

pub fn schedule_usage_flush() {
    {
        let mut g = runtime().lock().unwrap_or_else(|e| e.into_inner());
        if g.corrupt_locked || is_aux_corrupted(USAGE_STORE_NAME) {
            return;
        }
        g.revision = g.revision.wrapping_add(1);
        g.dirty = true;
    }
    schedule_usage_flush_after(FLUSH_DELAY_MS);
}

#[doc(hidden)]
pub fn set_usage_flush_retry_delay_ms_for_test(ms: u64) {
    USAGE_RETRY_DELAY_MS.store(ms, Ordering::Relaxed);
}

#[doc(hidden)]
pub fn reset_usage_runtime_for_test() {
    let _flush_guard = flush_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut g = runtime().lock().unwrap_or_else(|e| e.into_inner());
    let next_gen = g.generation.wrapping_add(1);
    *g = UsageRuntime {
        generation: next_gen,
        ..UsageRuntime::default()
    };
}
