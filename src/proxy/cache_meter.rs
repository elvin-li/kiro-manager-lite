//! 上游缺少缓存统计时，按账号和实际模型估算提示缓存的读写量。
//! 只保存消息边界的前缀指纹，命中时续期。短提示不参与估算，上游真实用量优先。

use crate::proxy::convert::{NormMessage, NormTool};
use crate::utils::now_ms;
use sha1::{Digest, Sha1};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

/// 缓存多久没用就过期：Anthropic 提示缓存的默认 TTL（5 分钟）。
const TTL_MS: i64 = 5 * 60 * 1000;
/// 能进缓存的最短提示 token 数。
const MIN_CACHEABLE_TOKENS: u64 = 1_024;
/// 最多记录多少段前缀，超过时淘汰最久未使用的。
const MAX_ENTRIES: usize = 20_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheEstimate {
    pub read_tokens: u64,
    pub write_tokens: u64,
}

/// 一次请求的前缀指纹：每条消息边界一个 SHA-1 hex。
#[derive(Debug, Clone, Default)]
pub struct PromptPrefixes {
    hashes: Vec<String>,
}

/// 边界指纹累积整段前缀，任意位置的修改都会影响其后的匹配结果。
pub fn prompt_prefixes(system: &str, tools: &[NormTool], messages: &[NormMessage]) -> PromptPrefixes {
    let tools_json = serde_json::to_string(tools).unwrap_or_else(|_| "[]".to_string());
    let mut blocks = Vec::with_capacity(1 + messages.len());
    blocks.push(format!("{system}\n{tools_json}"));
    for msg in messages {
        blocks.push(serde_json::to_string(msg).unwrap_or_default());
    }

    let mut hashes = Vec::with_capacity(blocks.len());
    let mut prev = String::new();
    for block in blocks {
        let mut hasher = Sha1::new();
        hasher.update(prev.as_bytes());
        hasher.update(b"\0");
        hasher.update(block.as_bytes());
        prev = hex::encode(hasher.finalize());
        hashes.push(prev.clone());
    }
    PromptPrefixes { hashes }
}

struct CacheEntry {
    at: i64,
    tokens: u64,
    gen: u64,
}

#[derive(Default)]
struct MeterStore {
    entries: HashMap<String, CacheEntry>,
    order: VecDeque<(String, u64)>,
    next_gen: u64,
}

impl MeterStore {
    fn touch(&mut self, key: String, now: i64, tokens: u64) {
        self.next_gen = self.next_gen.wrapping_add(1);
        let gen = self.next_gen;
        self.entries.insert(key.clone(), CacheEntry { at: now, tokens, gen });
        self.order.push_back((key, gen));
        while self.entries.len() > MAX_ENTRIES {
            let Some((old_key, old_gen)) = self.order.pop_front() else {
                break;
            };
            if self
                .entries
                .get(&old_key)
                .map(|e| e.gen == old_gen)
                .unwrap_or(false)
            {
                self.entries.remove(&old_key);
            }
        }
        // 避免队列里积压太多过期 generation
        if self.order.len() > MAX_ENTRIES * 2 {
            self.order.retain(|(k, g)| {
                self.entries
                    .get(k)
                    .map(|e| e.gen == *g)
                    .unwrap_or(false)
            });
        }
    }

    fn meter(&mut self, scope: &str, prefixes: &PromptPrefixes, total_input_tokens: u64, now: i64) -> CacheEstimate {
        let Some(last) = prefixes.hashes.last() else {
            return CacheEstimate::default();
        };
        if total_input_tokens == 0 {
            return CacheEstimate::default();
        }

        let mut read_tokens = 0u64;
        for hash in prefixes.hashes.iter().rev() {
            let key = format!("{scope}\0{hash}");
            let hit = self.entries.get(&key).map(|e| (e.at, e.tokens));
            let Some((at, tokens)) = hit else {
                continue;
            };
            if now - at > TTL_MS {
                self.entries.remove(&key);
                continue;
            }
            read_tokens = total_input_tokens.min(tokens);
            self.touch(key, now, tokens);
            break;
        }

        if total_input_tokens < MIN_CACHEABLE_TOKENS {
            return CacheEstimate {
                read_tokens,
                write_tokens: 0,
            };
        }

        let last_key = format!("{scope}\0{last}");
        self.touch(last_key, now, total_input_tokens);
        CacheEstimate {
            read_tokens,
            write_tokens: total_input_tokens.saturating_sub(read_tokens),
        }
    }
}

static STORE: OnceLock<Mutex<MeterStore>> = OnceLock::new();

fn store() -> &'static Mutex<MeterStore> {
    STORE.get_or_init(|| Mutex::new(MeterStore::default()))
}

/// 估算本次请求的缓存读写，并把本次整段提示记入缓存（只在请求成功后调用）。
pub fn meter_prompt_cache(
    scope: &str,
    prefixes: &PromptPrefixes,
    total_input_tokens: u64,
) -> CacheEstimate {
    meter_prompt_cache_at(scope, prefixes, total_input_tokens, now_ms())
}

pub fn meter_prompt_cache_at(
    scope: &str,
    prefixes: &PromptPrefixes,
    total_input_tokens: u64,
    now: i64,
) -> CacheEstimate {
    store()
        .lock()
        .unwrap()
        .meter(scope, prefixes, total_input_tokens, now)
}

pub fn clear_cache_meter() {
    let mut g = store().lock().unwrap();
    g.entries.clear();
    g.order.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: &str, text: &str) -> NormMessage {
        NormMessage {
            role: role.to_string(),
            text: text.to_string(),
            images: Vec::new(),
            tool_uses: Vec::new(),
            tool_results: Vec::new(),
        }
    }

    #[test]
    fn miss_prefix_hit_and_ttl_expiry() {
        let mut meter = MeterStore::default();
        let t0 = 10_000_000i64;
        let p1 = prompt_prefixes("sys", &[], &[msg("user", "turn1")]);

        // First call writes cache
        let e1 = meter.meter("acct\0model", &p1, 2000, t0);
        assert_eq!(e1, CacheEstimate { read_tokens: 0, write_tokens: 2000 });

        // Second call appends turn -> hits turn1 prefix
        let p2 = prompt_prefixes(
            "sys",
            &[],
            &[msg("user", "turn1"), msg("assistant", "reply1"), msg("user", "turn2")],
        );
        let e2 = meter.meter("acct\0model", &p2, 2600, t0 + 30_000);
        assert_eq!(e2, CacheEstimate { read_tokens: 2000, write_tokens: 600 });

        // After TTL, prefix is expired
        let e3 = meter.meter("acct\0model", &p2, 2600, t0 + TTL_MS + 60_000);
        assert_eq!(e3, CacheEstimate { read_tokens: 0, write_tokens: 2600 });
    }

    #[test]
    fn short_prompt_not_cached() {
        let mut meter = MeterStore::default();
        let p = prompt_prefixes("sys", &[], &[msg("user", "hi")]);
        let e = meter.meter("acct\0model", &p, 500, 1_000);
        assert_eq!(e, CacheEstimate { read_tokens: 0, write_tokens: 0 });
    }
}
