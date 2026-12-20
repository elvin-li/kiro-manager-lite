use crate::proxy::usage_store::{flush_usage, schedule_usage_flush, with_key_usage};
use crate::store::{
    get_proxy_api_keys, get_proxy_config, save_proxy_config, set_proxy_api_keys,
};
use crate::types::{
    ProxyApiKey, ProxyApiKeyView, ProxyKeyStats, ProxyKeyUsage, ProxyKeyUsageRecord,
    PROXY_DEFAULT_KEY_ID,
};
use crate::utils::now_ms;
use chrono::{Local, TimeZone};
use rand::RngCore;
use serde_json::{json, Map};
use std::collections::HashMap;
use uuid::Uuid;

const MAX_RECENT_RECORDS: usize = 200;
const RECENT_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const MAX_MODELS_PER_KEY: usize = 64;
const MAX_MODEL_KEY_LEN: usize = 96;
const OTHER_MODEL_BUCKET: &str = "_other";

pub fn generate_proxy_key() -> String {
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    format!("sk-{}", hex::encode(bytes))
}

fn empty_stats() -> ProxyKeyStats {
    ProxyKeyStats::default()
}

fn empty_usage(key_id: &str) -> ProxyKeyUsage {
    ProxyKeyUsage {
        key_id: key_id.to_string(),
        total: empty_stats(),
        by_model: HashMap::new(),
        by_day: HashMap::new(),
        recent: Vec::new(),
        last_used_at: None,
    }
}

fn stats_of(key_id: &str) -> ProxyKeyStats {
    with_key_usage(|map| map.get(key_id).map(|u| u.total.clone()).unwrap_or_default())
}

fn day_key(at: i64) -> String {
    Local
        .timestamp_millis_opt(at)
        .single()
        .unwrap_or_else(Local::now)
        .format("%Y-%m-%d")
        .to_string()
}

fn add_stats(stats: &mut ProxyKeyStats, record: &ProxyKeyUsageRecord) {
    stats.requests += 1;
    if !record.ok {
        stats.failed += 1;
    }
    stats.credits += record.credits;
    stats.input_tokens += record.input_tokens;
    stats.output_tokens += record.output_tokens;
}

fn normalize_model_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "unknown".to_string();
    }
    trimmed.chars().take(MAX_MODEL_KEY_LEN).collect()
}

pub fn record_key_usage(key_id: &str, record: ProxyKeyUsageRecord) {
    with_key_usage(|map| {
        let usage = map
            .entry(key_id.to_string())
            .or_insert_with(|| empty_usage(key_id));

        let model_key = normalize_model_key(&record.model);
        let bucket = if usage.by_model.contains_key(&model_key)
            || usage.by_model.len() < MAX_MODELS_PER_KEY
        {
            model_key
        } else {
            OTHER_MODEL_BUCKET.to_string()
        };

        add_stats(&mut usage.total, &record);
        add_stats(usage.by_model.entry(bucket).or_default(), &record);
        add_stats(
            usage.by_day.entry(day_key(record.at)).or_default(),
            &record,
        );
        let cutoff = record.at - RECENT_RETENTION_MS;
        usage.last_used_at = Some(record.at);
        usage.recent.insert(0, record);
        usage.recent.retain(|r| r.at >= cutoff);
        usage.recent.truncate(MAX_RECENT_RECORDS);
    });
    schedule_usage_flush();
}

pub fn proxy_key_usage(key_id: &str) -> ProxyKeyUsage {
    with_key_usage(|map| {
        map.get(key_id)
            .cloned()
            .unwrap_or_else(|| empty_usage(key_id))
    })
}

pub fn reset_proxy_key_usage(key_id: &str) {
    with_key_usage(|map| {
        map.remove(key_id);
    });
    flush_usage();
}

fn normalize_limit(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

fn default_key() -> Option<ProxyApiKey> {
    let config = get_proxy_config();
    let key = config.api_key.trim().to_string();
    if key.is_empty() {
        return None;
    }
    let name = config.default_key_name.trim().to_string();
    Some(ProxyApiKey {
        id: PROXY_DEFAULT_KEY_ID.to_string(),
        name: if name.is_empty() {
            "默认".to_string()
        } else {
            name
        },
        key,
        credit_limit: normalize_limit(config.default_key_credit_limit),
        enabled: true,
        created_at: 0,
        is_default: Some(true),
        extra: Map::new(),
    })
}

fn all_keys() -> Vec<ProxyApiKey> {
    let mut out = Vec::new();
    if let Some(def) = default_key() {
        out.push(def);
    }
    out.extend(get_proxy_api_keys());
    out
}

pub fn list_proxy_keys() -> Vec<ProxyApiKeyView> {
    let keys = all_keys();
    with_key_usage(|map| {
        keys.into_iter()
            .map(|k| {
                let u = map.get(&k.id);
                ProxyApiKeyView {
                    id: k.id,
                    name: k.name,
                    key: k.key,
                    credit_limit: k.credit_limit,
                    enabled: k.enabled,
                    created_at: k.created_at,
                    is_default: k.is_default,
                    total: u.map(|x| x.total.clone()).unwrap_or_default(),
                    last_used_at: u.and_then(|x| x.last_used_at),
                }
            })
            .collect()
    })
}

fn to_base36(mut n: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_string();
    }
    let mut buf = Vec::new();
    while n > 0 {
        buf.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    buf.reverse();
    String::from_utf8(buf).unwrap_or_else(|_| "0".to_string())
}

pub fn create_proxy_key(name: Option<String>, credit_limit: Option<f64>) -> ProxyApiKeyView {
    let mut keys = get_proxy_api_keys();
    let now = now_ms();
    let cleaned_name = name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let b36 = to_base36(now.max(0) as u64);
            let tail: String = b36
                .chars()
                .rev()
                .take(6)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            format!("key-{tail}")
        });

    let entry = ProxyApiKey {
        id: Uuid::new_v4().to_string(),
        name: cleaned_name,
        key: generate_proxy_key(),
        credit_limit: normalize_limit(credit_limit.unwrap_or(0.0)),
        enabled: true,
        created_at: now,
        is_default: None,
        extra: Map::new(),
    };
    keys.push(entry.clone());
    set_proxy_api_keys(keys);

    ProxyApiKeyView {
        id: entry.id,
        name: entry.name,
        key: entry.key,
        credit_limit: entry.credit_limit,
        enabled: entry.enabled,
        created_at: entry.created_at,
        is_default: entry.is_default,
        total: empty_stats(),
        last_used_at: None,
    }
}

pub fn update_proxy_key(
    id: &str,
    name: Option<String>,
    credit_limit: Option<f64>,
    enabled: Option<bool>,
) -> Result<(), String> {
    if id == PROXY_DEFAULT_KEY_ID {
        if enabled == Some(false) {
            return Err("当前使用的 Key 不能停用，可以先使用别的 Key".to_string());
        }
        let mut patch = Map::new();
        if let Some(n) = name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            patch.insert("defaultKeyName".to_string(), json!(n));
        }
        if let Some(limit) = credit_limit {
            patch.insert(
                "defaultKeyCreditLimit".to_string(),
                json!(normalize_limit(limit)),
            );
        }
        save_proxy_config(serde_json::Value::Object(patch));
        return Ok(());
    }

    let mut keys = get_proxy_api_keys();
    let Some(item) = keys.iter_mut().find(|k| k.id == id) else {
        return Err("这个 Key 不存在，可能已被删除".to_string());
    };
    if let Some(n) = name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        item.name = n.to_string();
    }
    if let Some(limit) = credit_limit {
        item.credit_limit = normalize_limit(limit);
    }
    if let Some(en) = enabled {
        item.enabled = en;
    }
    set_proxy_api_keys(keys);
    Ok(())
}

pub fn delete_proxy_key(id: &str) -> Result<(), String> {
    if id == PROXY_DEFAULT_KEY_ID {
        return Err("默认 Key 不能删除，可以重新生成".to_string());
    }
    let keys: Vec<ProxyApiKey> = get_proxy_api_keys()
        .into_iter()
        .filter(|k| k.id != id)
        .collect();
    set_proxy_api_keys(keys);
    reset_proxy_key_usage(id);
    Ok(())
}

pub fn set_default_proxy_key(id: &str) -> Result<(), String> {
    if id == PROXY_DEFAULT_KEY_ID {
        return Ok(());
    }
    let keys = get_proxy_api_keys();
    let Some(target) = keys.iter().find(|k| k.id == id).cloned() else {
        return Err("这个 Key 不存在，可能已被删除".to_string());
    };
    if !target.enabled {
        return Err("已停用的 Key 不能设为默认，请先启用".to_string());
    }

    let config = get_proxy_config();
    let old_default = config.api_key.trim().to_string();
    let mut rest: Vec<ProxyApiKey> = keys.into_iter().filter(|k| k.id != id).collect();
    let demoted_id = if !old_default.is_empty() {
        Some(Uuid::new_v4().to_string())
    } else {
        None
    };

    if let (false, Some(dem_id)) = (old_default.is_empty(), demoted_id.as_ref()) {
        let old_name = config.default_key_name.trim().to_string();
        let demoted_name = if !old_name.is_empty() && old_name != "默认" {
            old_name
        } else {
            "原默认 Key".to_string()
        };
        rest.insert(
            0,
            ProxyApiKey {
                id: dem_id.clone(),
                name: demoted_name,
                key: old_default,
                credit_limit: normalize_limit(config.default_key_credit_limit),
                enabled: true,
                created_at: now_ms(),
                is_default: None,
                extra: Map::new(),
            },
        );
    }

    with_key_usage(|map| {
        let default_usage = map.remove(PROXY_DEFAULT_KEY_ID);
        let target_usage = map.remove(id);
        if let Some(mut tu) = target_usage {
            tu.key_id = PROXY_DEFAULT_KEY_ID.to_string();
            map.insert(PROXY_DEFAULT_KEY_ID.to_string(), tu);
        }
        if let (Some(mut du), Some(dem_id)) = (default_usage, demoted_id.as_ref()) {
            du.key_id = dem_id.clone();
            map.insert(dem_id.clone(), du);
        }
    });

    set_proxy_api_keys(rest);
    save_proxy_config(json!({
        "apiKey": target.key,
        "defaultKeyName": target.name,
        "defaultKeyCreditLimit": normalize_limit(target.credit_limit),
    }));
    flush_usage();
    Ok(())
}

#[derive(Debug, Clone)]
pub enum KeyCheck {
    Ok {
        key_id: Option<String>,
        key_name: Option<String>,
        key_value: Option<String>,
    },
    Err {
        status: u16,
        message: String,
    },
}

fn same_key(a: &str, b: &str) -> bool {
    let xb = a.as_bytes();
    let yb = b.as_bytes();
    if xb.len() != yb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in xb.iter().zip(yb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn check_proxy_key(given: &str, required: bool) -> KeyCheck {
    let keys = all_keys();
    let matched = if given.is_empty() {
        None
    } else {
        keys.iter().find(|k| same_key(&k.key, given))
    };

    let Some(m) = matched else {
        if !required {
            return KeyCheck::Ok {
                key_id: None,
                key_name: None,
                key_value: None,
            };
        }
        if keys.is_empty() {
            return KeyCheck::Err {
                status: 401,
                message: "本地反代要求 API Key，但还没设置，请在「本地反代」页面生成一个"
                    .to_string(),
            };
        }
        return KeyCheck::Err {
            status: 401,
            message: "API Key 不正确".to_string(),
        };
    };

    if !m.enabled {
        return KeyCheck::Err {
            status: 401,
            message: format!("API Key「{}」已停用", m.name),
        };
    }

    if m.credit_limit > 0.0 {
        let used = stats_of(&m.id).credits;
        if used >= m.credit_limit {
            return KeyCheck::Err {
                status: 429,
                message: format!(
                    "API Key「{}」额度已用完（{:.2} / {}）",
                    m.name, used, m.credit_limit
                ),
            };
        }
    }

    KeyCheck::Ok {
        key_id: Some(m.id.clone()),
        key_name: Some(m.name.clone()),
        key_value: Some(m.key.clone()),
    }
}
