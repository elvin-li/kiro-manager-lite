// profileArn 解析缓存与并发去重：先试本地已有 ARN，缺失或被 profile 相关 400/403 拒绝时才查上游
use crate::kiro::api::list_available_profiles_checked;
use crate::kiro::auth::{
    is_social_login, KIRO_BUILDER_ID_PLACEHOLDER_ARN, KIRO_SOCIAL_PROFILE_ARN,
};
use crate::kiro::endpoints::service_region;
use crate::utils::now_ms;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tokio::sync::watch;

const PROFILE_ARN_TTL_MS: i64 = 10 * 60 * 1000;

/// 账号身份信息：决定请求头与 profileArn 的取法
#[derive(Debug, Clone, Default)]
pub struct AccountIdentity {
    pub profile_arn: Option<String>,
    pub region: Option<String>,
    pub idp: Option<String>,
    pub auth_method: Option<String>,
}

/// profileArn 查询用途：用于区分并发请求去重队列
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileOperation {
    Usage,
    Models,
    Chat,
    Control,
    ProxyChat,
}

impl ProfileOperation {
    fn route_key(self) -> &'static str {
        match self {
            ProfileOperation::Models | ProfileOperation::Chat => "models-chat",
            ProfileOperation::Usage => "usage",
            ProfileOperation::Control => "control",
            ProfileOperation::ProxyChat => "proxyChat",
        }
    }
}

struct CacheEntry {
    arn: String,
    expires_at: i64,
}

type PendingMap = HashMap<String, watch::Receiver<Option<Result<Vec<String>, String>>>>;

static PROFILE_ARN_CACHE: OnceLock<Mutex<HashMap<String, CacheEntry>>> = OnceLock::new();
static PENDING_PROFILES: OnceLock<Mutex<PendingMap>> = OnceLock::new();

fn cache_lock() -> &'static Mutex<HashMap<String, CacheEntry>> {
    PROFILE_ARN_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pending_lock() -> &'static Mutex<PendingMap> {
    PENDING_PROFILES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 生成按 token 哈希、服务区域、idp、authMethod 隔离的缓存键
pub fn profile_key(access_token: &str, identity: &AccountIdentity) -> String {
    let mut hasher = Sha256::new();
    hasher.update(access_token.as_bytes());
    let token_hash = hex::encode(hasher.finalize());
    format!(
        "{token_hash}|{}|{}|{}",
        service_region(identity.region.as_deref()),
        identity.idp.as_deref().unwrap_or(""),
        identity.auth_method.as_deref().unwrap_or(""),
    )
}

/// 清除单个账号身份对应的 profileArn 缓存
pub fn invalidate_profile_arn_cache(access_token: &str, identity: &AccountIdentity) {
    let key = profile_key(access_token, identity);
    cache_lock().lock().unwrap().remove(&key);
}

/// 清空全部 profileArn 缓存
pub fn clear_profile_arn_cache() {
    cache_lock().lock().unwrap().clear();
}

struct PendingGuard(String);

impl Drop for PendingGuard {
    fn drop(&mut self) {
        pending_lock().lock().unwrap().remove(&self.0);
    }
}

async fn lookup_profile(
    key: &str,
    access_token: &str,
    region: Option<&str>,
    operation: ProfileOperation,
) -> Result<Vec<String>, String> {
    let pending_key = format!("{}|{key}", operation.route_key());
    let role = {
        let mut map = pending_lock().lock().unwrap();
        if let Some(rx) = map.get(&pending_key) {
            Err(rx.clone())
        } else {
            let (tx, rx) = watch::channel(None);
            map.insert(pending_key.clone(), rx);
            Ok(tx)
        }
    };

    match role {
        Ok(tx) => {
            let _guard = PendingGuard(pending_key);
            let result = list_available_profiles_checked(access_token, region)
                .await
                .map(|profiles| {
                    let mut unique = Vec::new();
                    for raw in profiles {
                        let arn = raw.trim();
                        if !arn.is_empty()
                            && arn != KIRO_BUILDER_ID_PLACEHOLDER_ARN
                            && !unique.iter().any(|existing: &String| existing == arn)
                        {
                            unique.push(arn.to_string());
                        }
                    }
                    let now = now_ms();
                    let mut cache = cache_lock().lock().unwrap();
                    cache.retain(|_, entry| entry.expires_at > now);
                    if let Some(first) = unique.first() {
                        cache.insert(
                            key.to_string(),
                            CacheEntry {
                                arn: first.clone(),
                                expires_at: now + PROFILE_ARN_TTL_MS,
                            },
                        );
                    }
                    unique
                });
            let _ = tx.send(Some(result.clone()));
            result
        }
        Err(mut rx) => loop {
            if let Some(ref val) = *rx.borrow() {
                return val.clone();
            }
            if rx.changed().await.is_err() {
                return Err("ListAvailableProfiles 并发等待中断".to_string());
            }
        },
    }
}

enum IterPhase {
    Init,
    YieldedSaved,
    YieldedCached,
    Remote { list: Vec<String>, idx: usize },
    Done,
}

/// 惰性异步候选迭代器：先返回本地/缓存值，只有调用方继续请求下一个时才会查询上游
pub struct ProfileArnIter {
    access_token: String,
    identity: AccountIdentity,
    operation: ProfileOperation,
    key: String,
    saved: Option<String>,
    known: Option<String>,
    fixed_queue: Vec<String>,
    fixed_idx: usize,
    is_fixed: bool,
    phase: IterPhase,
}

impl ProfileArnIter {
    /// 获取下一个候选 profileArn；返回 `Ok(None)` 表示候选已耗尽
    pub async fn next(&mut self) -> Result<Option<String>, String> {
        if self.is_fixed {
            if self.fixed_idx < self.fixed_queue.len() {
                let val = self.fixed_queue[self.fixed_idx].clone();
                self.fixed_idx += 1;
                return Ok(Some(val));
            }
            return Ok(None);
        }

        loop {
            match &mut self.phase {
                IterPhase::Init => {
                    if let Some(ref saved) = self.saved {
                        self.phase = IterPhase::YieldedSaved;
                        return Ok(Some(saved.clone()));
                    }
                    self.phase = IterPhase::YieldedSaved;
                }
                IterPhase::YieldedSaved => {
                    if let Some(ref known) = self.known {
                        if self.saved.as_deref() != Some(known.as_str()) {
                            self.phase = IterPhase::YieldedCached;
                            return Ok(Some(known.clone()));
                        }
                    }
                    self.phase = IterPhase::YieldedCached;
                }
                IterPhase::YieldedCached => {
                    // 缓存值已被拒绝（或不存在），先移除旧缓存再向服务端重新解析
                    if let Some(ref known) = self.known {
                        let mut cache = cache_lock().lock().unwrap();
                        if cache.get(&self.key).map(|e| e.arn.as_str()) == Some(known.as_str()) {
                            cache.remove(&self.key);
                        }
                    }
                    let resolved = match lookup_profile(
                        &self.key,
                        &self.access_token,
                        self.identity.region.as_deref(),
                        self.operation,
                    )
                    .await
                    {
                        Ok(list) => list,
                        Err(err) => {
                            self.phase = IterPhase::Done;
                            // 缺少企业 ARN 时直接返回查询错误；已有候选被拒则让调用方保留原始请求错误
                            if self.saved.is_none()
                                && self.known.is_none()
                                && self.identity.idp.as_deref() == Some("Enterprise")
                            {
                                return Err(err);
                            }
                            Vec::new()
                        }
                    };
                    let mut candidates: Vec<String> = if self.operation == ProfileOperation::Control
                    {
                        resolved.clone()
                    } else {
                        resolved.iter().take(1).cloned().collect()
                    };
                    if resolved.is_empty()
                        && self.saved.is_none()
                        && self.known.is_none()
                        && self.identity.idp.as_deref() != Some("Enterprise")
                    {
                        candidates.push(KIRO_BUILDER_ID_PLACEHOLDER_ARN.to_string());
                    }
                    self.phase = IterPhase::Remote {
                        list: candidates,
                        idx: 0,
                    };
                }
                IterPhase::Remote { list, idx } => {
                    while *idx < list.len() {
                        let arn = list[*idx].clone();
                        *idx += 1;
                        if self.saved.as_deref() == Some(arn.as_str())
                            || self.known.as_deref() == Some(arn.as_str())
                        {
                            continue;
                        }
                        return Ok(Some(arn));
                    }
                    if let Some(first) = list.first() {
                        let mut cache = cache_lock().lock().unwrap();
                        if cache.get(&self.key).map(|e| e.arn.as_str()) == Some(first.as_str()) {
                            cache.remove(&self.key);
                        }
                    }
                    self.phase = IterPhase::Done;
                    return Ok(None);
                }
                IterPhase::Done => return Ok(None),
            }
        }
    }
}

/// 构造惰性 profileArn 候选迭代器
pub fn profile_arn_candidates(
    access_token: &str,
    identity: AccountIdentity,
    operation: ProfileOperation,
) -> ProfileArnIter {
    let stored = identity
        .profile_arn
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let social = is_social_login(identity.auth_method.as_deref(), identity.idp.as_deref());
    let is_enterprise = identity.idp.as_deref() == Some("Enterprise");

    // 旧数据可能把 Builder ID 占位符存进了社交或企业账号
    let saved = match stored {
        Some(ref s)
            if s == KIRO_BUILDER_ID_PLACEHOLDER_ARN && (social || is_enterprise) =>
        {
            None
        }
        other => other,
    };

    if social || identity.idp.as_deref() == Some("BuilderId") {
        let fixed = if social {
            KIRO_SOCIAL_PROFILE_ARN
        } else {
            KIRO_BUILDER_ID_PLACEHOLDER_ARN
        };
        let mut fixed_queue = Vec::with_capacity(2);
        if let Some(ref s) = saved {
            if s != fixed {
                fixed_queue.push(s.clone());
            }
        }
        fixed_queue.push(fixed.to_string());
        return ProfileArnIter {
            access_token: access_token.to_string(),
            identity,
            operation,
            key: String::new(),
            saved,
            known: None,
            fixed_queue,
            fixed_idx: 0,
            is_fixed: true,
            phase: IterPhase::Done,
        };
    }

    let key = profile_key(access_token, &identity);
    let now = now_ms();
    let known = cache_lock()
        .lock()
        .unwrap()
        .get(&key)
        .filter(|entry| entry.expires_at > now)
        .map(|entry| entry.arn.clone());

    ProfileArnIter {
        access_token: access_token.to_string(),
        identity,
        operation,
        key,
        saved,
        known,
        fixed_queue: Vec::new(),
        fixed_idx: 0,
        is_fixed: false,
        phase: IterPhase::Init,
    }
}

fn parse_http_status(message: &str) -> Option<u16> {
    let rest = message
        .strip_prefix("HTTP ")
        .or_else(|| message.split("HTTP ").nth(1))?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() == 3 {
        digits.parse::<u16>().ok()
    } else {
        None
    }
}

fn contains_profile_arn_hint(lower: &str) -> bool {
    lower.contains("profilearn") || lower.contains("profile_arn") || lower.contains("profile arn")
}

/// 检查错误文案是否包含封禁/停用/令牌过期（这类错误绝不能重试其他 profileArn）
pub fn is_non_retryable_profile_message(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("suspend")
        || lower.contains("banned")
        || lower.contains("token expired")
        || lower.contains("token has expired")
        || lower.contains("expired token")
}

/// 仅对可能与 profile 有关的 403 或含 profileArn 的 400 允许尝试其他候选
pub fn may_retry_profile_status(status: Option<u16>, message: &str) -> bool {
    if is_non_retryable_profile_message(message) {
        return false;
    }
    let lower = message.to_lowercase();
    matches!(status, Some(403)) || (status == Some(400) && contains_profile_arn_hint(&lower))
}

/// 从 `HTTP <code>: ...` 格式的错误文案判断是否可重试其他 profileArn
pub fn may_retry_profile(error: &str) -> bool {
    may_retry_profile_status(parse_http_status(error), error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn may_retry_profile_filters_correctly() {
        assert!(may_retry_profile("HTTP 403: AccessDenied"));
        assert!(may_retry_profile("HTTP 400: Invalid profileArn provided"));
        assert!(may_retry_profile("HTTP 400: missing profile_arn"));
        assert!(!may_retry_profile("HTTP 400: bad request"));
        assert!(!may_retry_profile("HTTP 401: Unauthorized"));
        assert!(!may_retry_profile("HTTP 403: TEMPORARILY_SUSPENDED"));
        assert!(!may_retry_profile("HTTP 403: account banned"));
        assert!(!may_retry_profile("HTTP 403: token has expired"));
        assert!(!may_retry_profile("HTTP 400: expired token profileArn"));
        assert!(!may_retry_profile("HTTP 429: TooManyRequests"));
        assert!(!may_retry_profile("HTTP 500: Internal error"));
    }

    #[test]
    fn cache_invalidate_and_clear() {
        clear_profile_arn_cache();
        let identity = AccountIdentity {
            profile_arn: None,
            region: Some("us-east-1".to_string()),
            idp: Some("Enterprise".to_string()),
            auth_method: Some("IdC".to_string()),
        };
        let key = profile_key("tok-123", &identity);
        cache_lock().lock().unwrap().insert(
            key.clone(),
            CacheEntry {
                arn: "arn:aws:codewhisperer:us-east-1:111:profile/TEST".to_string(),
                expires_at: now_ms() + PROFILE_ARN_TTL_MS,
            },
        );
        assert!(cache_lock().lock().unwrap().contains_key(&key));
        invalidate_profile_arn_cache("tok-123", &identity);
        assert!(!cache_lock().lock().unwrap().contains_key(&key));

        cache_lock().lock().unwrap().insert(
            key.clone(),
            CacheEntry {
                arn: "arn:aws:codewhisperer:us-east-1:111:profile/TEST2".to_string(),
                expires_at: now_ms() + PROFILE_ARN_TTL_MS,
            },
        );
        clear_profile_arn_cache();
        assert!(cache_lock().lock().unwrap().is_empty());
    }
}
