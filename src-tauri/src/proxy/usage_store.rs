use crate::store::aux::{read_aux_value, write_aux_value};
use crate::store::take_legacy_proxy_usage;
use crate::types::{ProxyAccountUsage, ProxyKeyUsage};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const FLUSH_DELAY_MS: u64 = 1_500;
const USAGE_STORE_NAME: &str = "kiro-proxy-usage";

struct UsageCache {
    accounts: Vec<ProxyAccountUsage>,
    keys: HashMap<String, ProxyKeyUsage>,
}

#[derive(Default)]
struct UsageState {
    cache: Option<UsageCache>,
    scheduled: bool,
    generation: u64,
}

static STATE: OnceLock<Mutex<UsageState>> = OnceLock::new();

fn state() -> &'static Mutex<UsageState> {
    STATE.get_or_init(|| Mutex::new(UsageState::default()))
}

fn ensure_loaded_locked(g: &mut UsageState) {
    if g.cache.is_some() {
        return;
    }

    let root = read_aux_value(USAGE_STORE_NAME);
    let migrated = root
        .get("migrated")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if !migrated {
        let (legacy_accounts, legacy_keys) = take_legacy_proxy_usage();
        let initial = json!({
            "accounts": legacy_accounts,
            "keys": legacy_keys,
            "migrated": true,
        });
        write_aux_value(USAGE_STORE_NAME, &initial);
        g.cache = Some(UsageCache {
            accounts: legacy_accounts,
            keys: legacy_keys,
        });
        return;
    }

    let accounts = root
        .get("accounts")
        .and_then(|v| serde_json::from_value::<Vec<ProxyAccountUsage>>(v.clone()).ok())
        .unwrap_or_default();
    let keys = root
        .get("keys")
        .and_then(|v| serde_json::from_value::<HashMap<String, ProxyKeyUsage>>(v.clone()).ok())
        .unwrap_or_default();

    g.cache = Some(UsageCache { accounts, keys });
}

pub fn account_usage() -> Vec<ProxyAccountUsage> {
    let mut g = state().lock().unwrap();
    ensure_loaded_locked(&mut g);
    g.cache.as_ref().unwrap().accounts.clone()
}

pub fn with_account_usage<R>(f: impl FnOnce(&mut Vec<ProxyAccountUsage>) -> R) -> R {
    let mut g = state().lock().unwrap();
    ensure_loaded_locked(&mut g);
    f(&mut g.cache.as_mut().unwrap().accounts)
}

pub fn key_usage() -> HashMap<String, ProxyKeyUsage> {
    let mut g = state().lock().unwrap();
    ensure_loaded_locked(&mut g);
    g.cache.as_ref().unwrap().keys.clone()
}

pub fn with_key_usage<R>(f: impl FnOnce(&mut HashMap<String, ProxyKeyUsage>) -> R) -> R {
    let mut g = state().lock().unwrap();
    ensure_loaded_locked(&mut g);
    f(&mut g.cache.as_mut().unwrap().keys)
}

pub fn clear_account_usage() {
    {
        let mut g = state().lock().unwrap();
        ensure_loaded_locked(&mut g);
        g.cache.as_mut().unwrap().accounts.clear();
    }
    flush_usage();
}

pub fn flush_usage() {
    let payload: Option<Value> = {
        let mut g = state().lock().unwrap();
        g.scheduled = false;
        g.generation = g.generation.wrapping_add(1);
        g.cache.as_ref().map(|c| {
            json!({
                "accounts": c.accounts,
                "keys": c.keys,
                "migrated": true,
            })
        })
    };
    if let Some(val) = payload {
        write_aux_value(USAGE_STORE_NAME, &val);
    }
}

pub fn schedule_usage_flush() {
    let generation = {
        let mut g = state().lock().unwrap();
        if g.scheduled {
            return;
        }
        g.scheduled = true;
        g.generation
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS)).await;
            let should_flush = {
                let g = state().lock().unwrap();
                g.scheduled && g.generation == generation
            };
            if should_flush {
                flush_usage();
            }
        });
    } else {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS));
            let should_flush = {
                let g = state().lock().unwrap();
                g.scheduled && g.generation == generation
            };
            if should_flush {
                flush_usage();
            }
        });
    }
}
