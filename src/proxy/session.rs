//! 会话指纹与粘连：用于选择粘连账号和派生稳定的 conversationId / agentContinuationId。
//! 客户端标识只在本地使用，不会透传给上游。

use axum::http::HeaderMap;
use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, OnceLock};

use crate::utils::now_ms;

/// 与上游 / kiro.rs 默认值一致：一小时内的对话固定在同一账号。
pub const SESSION_TTL_MS: i64 = 60 * 60 * 1000;
/// 容量上限：超出时先清过期，再淘汰最早到期的。
const SESSION_CAPACITY: usize = 8_192;

const BILLING_HEADER: &str = "x-anthropic-billing-header:";
const SESSION_HEADERS: &[&str] = &[
    "x-session-affinity",
    "x-session-id",
    "session_id",
    "session-id",
    "conversation_id",
    "x-conversation-id",
];

static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").unwrap()
});
static SESSION_UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)session_([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})")
        .unwrap()
});
static SESSION_PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^session[_-]").unwrap());

/// 去掉开头那行 Claude Code 计费头。只认开头，正文中间出现的相同字样不动。
pub fn drop_billing_header(text: &str) -> String {
    let trimmed = text.trim_start();
    if !trimmed
        .get(..BILLING_HEADER.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(BILLING_HEADER))
    {
        return text.to_string();
    }
    match trimmed.find('\n') {
        Some(idx) => trimmed[idx + 1..].trim_start().to_string(),
        None => String::new(),
    }
}

/// 从 Anthropic 的 `metadata.user_id` 提取会话 UUID：
/// - 字符串 `user_<hash>_account__session_<uuid>`
/// - JSON `{"device_id":"…","session_id":"<uuid>"}`
pub fn anthropic_session_hint(metadata: Option<&Value>) -> Option<String> {
    let user_id = metadata
        .and_then(|v| v.as_object())
        .and_then(|m| m.get("user_id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;

    if user_id.starts_with('{') {
        if let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(user_id) {
            if let Some(sid) = parsed
                .get("session_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(sid.to_ascii_lowercase());
            }
            return None;
        }
    }

    SESSION_UUID_RE
        .captures(user_id)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_ascii_lowercase())
}

/// OpenAI Chat / Responses：Codex 等客户端用 `prompt_cache_key` 标识一段对话。
pub fn open_ai_session_hint(body: &Map<String, Value>) -> Option<String> {
    body.get("prompt_cache_key")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn header_session_hint(headers: &HeaderMap) -> Option<String> {
    for &name in SESSION_HEADERS {
        if let Some(val) = headers.get(name).and_then(|v| v.to_str().ok()) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let stripped = SESSION_PREFIX_RE.replace(trimmed, "");
                if !stripped.is_empty() {
                    return Some(stripped.into_owned());
                }
            }
        }
    }
    None
}

/// 指纹兜底所需的请求内容：系统提示与第一条 user 消息。
#[derive(Debug, Clone)]
pub struct SessionSeed<'a> {
    pub system: &'a str,
    pub first_user_text: &'a str,
    pub first_user_images: &'a [String],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxySession {
    /// 本地粘连键。
    pub key: String,
    /// 来源：`"client" | "header" | "fingerprint"`。
    pub source: &'static str,
    /// 发给上游的 conversationId：同一会话固定不变。
    pub conversation_id: String,
    /// 由 conversationId 确定性派生。
    pub agent_continuation_id: String,
}

fn uuid_from(seed: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    let mut digest: [u8; 32] = hasher.finalize().into();
    digest[6] = (digest[6] & 0x0f) | 0x40;
    digest[8] = (digest[8] & 0x3f) | 0x80;
    let h = hex::encode(&digest[..16]);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

fn fingerprint(seed: &SessionSeed<'_>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"kml.session.v1\0");
    hasher.update(drop_billing_header(seed.system).as_bytes());
    hasher.update(b"\0\x01");
    hasher.update(seed.first_user_text.as_bytes());
    for img in seed.first_user_images {
        hasher.update(b"\0");
        hasher.update(img.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// 解析一次请求所属的会话：客户端标识 → 请求头 → 内容指纹。
pub fn resolve_session(
    hint: Option<&str>,
    headers: &HeaderMap,
    seed: SessionSeed<'_>,
) -> ProxySession {
    let (key, source, raw_opt): (String, &'static str, Option<String>) =
        if let Some(h) = hint.map(str::trim).filter(|s| !s.is_empty()) {
            (format!("c:{h}"), "client", Some(h.to_string()))
        } else if let Some(h) = header_session_hint(headers) {
            (format!("h:{h}"), "header", Some(h))
        } else {
            (format!("f:{}", fingerprint(&seed)), "fingerprint", None)
        };

    let conversation_id = match raw_opt {
        Some(raw) if UUID_RE.is_match(&raw.to_ascii_lowercase()) => raw.to_ascii_lowercase(),
        _ => uuid_from(&format!("conversation:{key}")),
    };
    let agent_continuation_id = uuid_from(&format!("agent-continuation:{conversation_id}"));
    ProxySession {
        key,
        source,
        conversation_id,
        agent_continuation_id,
    }
}

// ============ 会话粘连存储 ============

#[derive(Debug, Clone)]
struct Binding {
    member_id: String,
    expires_at: i64,
}

#[derive(Default)]
struct SessionStore {
    bindings: HashMap<String, Binding>,
    bound_counts: HashMap<String, usize>,
}

impl SessionStore {
    fn adjust_count(&mut self, member_id: &str, delta: isize) {
        let cur = self.bound_counts.get(member_id).copied().unwrap_or(0) as isize;
        let next = cur + delta;
        if next > 0 {
            self.bound_counts.insert(member_id.to_string(), next as usize);
        } else {
            self.bound_counts.remove(member_id);
        }
    }

    fn remove_binding(&mut self, session_key: &str) {
        if let Some(binding) = self.bindings.remove(session_key) {
            self.adjust_count(&binding.member_id, -1);
        }
    }

    fn sweep_expired(&mut self, now: i64) {
        let expired: Vec<String> = self
            .bindings
            .iter()
            .filter(|(_, b)| b.expires_at <= now)
            .map(|(k, _)| k.clone())
            .collect();
        for k in expired {
            self.remove_binding(&k);
        }
    }

    fn bound_member(&mut self, session_key: &str, now: i64) -> Option<String> {
        let (member_id, expires_at) = self
            .bindings
            .get(session_key)
            .map(|b| (b.member_id.clone(), b.expires_at))?;
        if expires_at <= now {
            self.remove_binding(session_key);
            return None;
        }
        Some(member_id)
    }

    fn bind(&mut self, session_key: &str, member_id: &str, now: i64) {
        if let Some(existing) = self.bindings.get_mut(session_key) {
            if existing.member_id != member_id {
                let prev = existing.member_id.clone();
                existing.member_id = member_id.to_string();
                existing.expires_at = now + SESSION_TTL_MS;
                self.adjust_count(&prev, -1);
                self.adjust_count(member_id, 1);
            } else {
                existing.expires_at = now + SESSION_TTL_MS;
            }
            return;
        }
        if self.bindings.len() >= SESSION_CAPACITY {
            self.sweep_expired(now);
        }
        if self.bindings.len() >= SESSION_CAPACITY {
            if let Some(victim) = self
                .bindings
                .iter()
                .min_by_key(|(_, b)| b.expires_at)
                .map(|(k, _)| k.clone())
            {
                self.remove_binding(&victim);
            }
        }
        self.bindings.insert(
            session_key.to_string(),
            Binding {
                member_id: member_id.to_string(),
                expires_at: now + SESSION_TTL_MS,
            },
        );
        self.adjust_count(member_id, 1);
    }

    fn bound_count(&self, member_id: &str) -> usize {
        self.bound_counts.get(member_id).copied().unwrap_or(0)
    }
}

static STORE: OnceLock<Mutex<SessionStore>> = OnceLock::new();

fn store() -> &'static Mutex<SessionStore> {
    STORE.get_or_init(|| Mutex::new(SessionStore::default()))
}

/// 记下「这个账号/Key 成功服务了这个会话」，写入或续期 1 小时 TTL。
pub fn bind_session(session_key: &str, member_id: &str) {
    bind_session_at(session_key, member_id, now_ms());
}

fn bind_session_at(session_key: &str, member_id: &str, now: i64) {
    store().lock().unwrap().bind(session_key, member_id, now);
}

/// 绑定的账号确定用不了（额度耗尽、被封、凭证失效）时解绑，下次成功后再绑到别的号。
pub fn unbind_session(session_key: &str) {
    store().lock().unwrap().remove_binding(session_key);
}

/// 清空全部会话粘连缓存。
pub fn clear_sessions() {
    let mut g = store().lock().unwrap();
    g.bindings.clear();
    g.bound_counts.clear();
}

/// 清理已过期的会话绑定。
pub fn sweep_expired_sessions() {
    store().lock().unwrap().sweep_expired(now_ms());
}

/// 按会话粘连排出尝试顺序：
/// - 绑定的成员仍在池中 → 置于最前（`"hit"`）；
/// - 未绑定 → 在轮询顺序基础上按已绑会话数从少到多稳定排序（`"assign"`）；
/// - 绑定的成员已不在池中 → 解绑后按上述规则排序（`"reassign"`）。
pub fn order_by_session<T, F>(
    members: Vec<T>,
    session_key: &str,
    id_of: F,
) -> (Vec<T>, &'static str, Option<String>)
where
    F: Fn(&T) -> &str,
{
    order_by_session_at(members, session_key, now_ms(), id_of)
}

fn order_by_session_at<T, F>(
    mut members: Vec<T>,
    session_key: &str,
    now: i64,
    id_of: F,
) -> (Vec<T>, &'static str, Option<String>)
where
    F: Fn(&T) -> &str,
{
    let mut g = store().lock().unwrap();
    if let Some(bound_id) = g.bound_member(session_key, now) {
        if let Some(idx) = members.iter().position(|m| id_of(m) == bound_id) {
            let item = members.remove(idx);
            members.insert(0, item);
            return (members, "hit", Some(bound_id));
        }
        g.remove_binding(session_key);
        members.sort_by_key(|m| g.bound_count(id_of(m)));
        return (members, "reassign", Some(bound_id));
    }

    members.sort_by_key(|m| g.bound_count(id_of(m)));
    (members, "assign", None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn billing_header_is_dropped_only_at_start() {
        let with_header = "x-anthropic-billing-header: cc_version=1.0\n\nYou are helpful.";
        assert_eq!(drop_billing_header(with_header), "You are helpful.");

        let mid = "Intro\nx-anthropic-billing-header: keep me";
        assert_eq!(drop_billing_header(mid), mid);

        let utf8_boundary = "你好世界测试文本一二三四五六七八九十";
        assert_eq!(drop_billing_header(utf8_boundary), utf8_boundary);
    }

    #[test]
    fn anthropic_hint_parses_legacy_and_json() {
        let legacy = serde_json::json!({
            "user_id": "user_abc_account__session_11111111-2222-3333-4444-555555555555"
        });
        assert_eq!(
            anthropic_session_hint(Some(&legacy)).as_deref(),
            Some("11111111-2222-3333-4444-555555555555")
        );

        let modern = serde_json::json!({
            "user_id": r#"{"device_id":"d1","session_id":"AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE"}"#
        });
        assert_eq!(
            anthropic_session_hint(Some(&modern)).as_deref(),
            Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
        );

        let plain = serde_json::json!({ "user_id": "some-global-user" });
        assert_eq!(anthropic_session_hint(Some(&plain)), None);
    }

    #[test]
    fn resolve_session_priority_and_determinism() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-session-id",
            HeaderValue::from_static("session_99999999-8888-7777-6666-555555555555"),
        );
        let seed = SessionSeed {
            system: "sys",
            first_user_text: "hello",
            first_user_images: &[],
        };

        let s_hint = resolve_session(
            Some("11111111-2222-3333-4444-555555555555"),
            &headers,
            seed.clone(),
        );
        assert_eq!(s_hint.source, "client");
        assert_eq!(s_hint.conversation_id, "11111111-2222-3333-4444-555555555555");

        let s_hdr = resolve_session(None, &headers, seed.clone());
        assert_eq!(s_hdr.source, "header");
        assert_eq!(s_hdr.conversation_id, "99999999-8888-7777-6666-555555555555");

        let s_fp1 = resolve_session(
            None,
            &HeaderMap::new(),
            SessionSeed {
                system: "x-anthropic-billing-header: v1\nsys",
                first_user_text: "hello",
                first_user_images: &[],
            },
        );
        let s_fp2 = resolve_session(
            None,
            &HeaderMap::new(),
            SessionSeed {
                system: "x-anthropic-billing-header: v2\nsys",
                first_user_text: "hello",
                first_user_images: &[],
            },
        );
        assert_eq!(s_fp1.source, "fingerprint");
        assert_eq!(s_fp1.key, s_fp2.key);
        assert_eq!(s_fp1.conversation_id, s_fp2.conversation_id);
        assert_eq!(s_fp1.agent_continuation_id, s_fp2.agent_continuation_id);
    }

    #[test]
    fn sticky_assign_hit_reassign_and_ttl() {
        let mut s = SessionStore::default();
        let t0 = 1_000_000i64;
        let members = vec!["a", "b", "c"];

        // First request -> assign (order preserved since counts are equal)
        assert!(s.bound_member("k1", t0).is_none());
        s.bind("k1", "b", t0);
        assert_eq!(s.bound_count("b"), 1);

        // Next session prefers least-bound ("a" or "c" before "b")
        let mut pool = members.clone();
        pool.sort_by_key(|m| s.bound_count(m));
        assert_eq!(pool[2], "b");

        // Hit before TTL
        assert_eq!(
            s.bound_member("k1", t0 + SESSION_TTL_MS - 1).as_deref(),
            Some("b")
        );

        // Expired at TTL
        assert_eq!(s.bound_member("k1", t0 + SESSION_TTL_MS), None);
        assert_eq!(s.bound_count("b"), 0);
    }

    #[test]
    fn order_by_session_outcomes_and_clear() {
        // Use unique keys so parallel tests don't collide.
        let key_a = "test:sticky:outcome:a";
        let key_b = "test:sticky:outcome:b";
        let t0 = now_ms();

        let (ord1, act1, bound1) =
            order_by_session_at(vec!["m1", "m2"], key_a, t0, |m| *m);
        assert_eq!(act1, "assign");
        assert!(bound1.is_none());
        assert_eq!(ord1, vec!["m1", "m2"]);

        bind_session_at(key_a, "m2", t0);
        let (ord2, act2, bound2) =
            order_by_session_at(vec!["m1", "m2"], key_a, t0 + 1000, |m| *m);
        assert_eq!(act2, "hit");
        assert_eq!(bound2.as_deref(), Some("m2"));
        assert_eq!(ord2, vec!["m2", "m1"]);

        // Member removed from pool -> reassign
        let (ord3, act3, bound3) =
            order_by_session_at(vec!["m1", "m3"], key_a, t0 + 2000, |m| *m);
        assert_eq!(act3, "reassign");
        assert_eq!(bound3.as_deref(), Some("m2"));
        assert_eq!(ord3.len(), 2);

        // After clear_sessions, key_b is unassigned
        bind_session_at(key_b, "m1", t0);
        clear_sessions();
        let (_, act4, _) = order_by_session_at(vec!["m1", "m2"], key_b, t0 + 3000, |m| *m);
        assert_eq!(act4, "assign");
    }
}
