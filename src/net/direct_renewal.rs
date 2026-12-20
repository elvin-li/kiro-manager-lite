//! 直连模式下由服务端代为刷新令牌。
//!
//! 当请求在账号会话作用域内通过直连隧道发出时，会附带该账号的刷新凭据（`x-kiro-direct-refresh`）。
//! 若上游因令牌失效拒绝，服务端会刷新一次并重发，再通过 `x-kiro-direct-renewed` 返回新令牌。
//! 本模块严格限定于直连隧道：中继模式会把请求头原样转发给 Kiro，绝不能调用本模块注入刷新头。

use crate::kiro::endpoints::kiro_user_agent;
use crate::logging::log;
use crate::types::Account;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

pub const DIRECT_REFRESH_HEADER: &str = "x-kiro-direct-refresh";
pub const DIRECT_RENEWED_HEADER: &str = "x-kiro-direct-renewed";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DirectRenewal {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
}

pub type RenewalFuture = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'static>>;
pub type RenewalHandler =
    Arc<dyn Fn(Account, String, DirectRenewal) -> RenewalFuture + Send + Sync + 'static>;

static HANDLER: OnceLock<Mutex<Option<RenewalHandler>>> = OnceLock::new();

/// 注册服务端刷新令牌后的落盘回调，避免网络层反向依赖存储与 IDE 同步模块。
pub fn on_direct_renewal<F, Fut>(handler: F)
where
    F: Fn(Account, String, DirectRenewal) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), String>> + Send + 'static,
{
    let cell = HANDLER.get_or_init(|| Mutex::new(None));
    if let Ok(mut g) = cell.lock() {
        *g = Some(Arc::new(move |account, previous_refresh, renewal| {
            Box::pin(handler(account, previous_refresh, renewal))
        }));
    }
}

#[derive(Debug, Clone)]
struct SessionInner {
    account: Account,
    access_token: String,
    refresh_token: String,
    /// 本会话中出现过的访问令牌集合；仅替换属于该账号的 Authorization。
    known: HashSet<String>,
}

/// 账号级直连刷新会话。
#[derive(Debug, Clone)]
pub struct AccountSession {
    inner: Arc<Mutex<SessionInner>>,
}

impl AccountSession {
    /// 为账号建立会话。没有 refresh_token 时返回 `None`，相关请求按原样发送。
    pub fn from_account(account: Option<&Account>) -> Option<Self> {
        let account = account?;
        let refresh_token = account.credentials.refresh_token.trim().to_string();
        if refresh_token.is_empty() {
            return None;
        }
        let access_token = account.credentials.access_token.clone();
        let mut known = HashSet::new();
        if !access_token.is_empty() {
            known.insert(access_token.clone());
        }
        Some(Self {
            inner: Arc::new(Mutex::new(SessionInner {
                account: account.clone(),
                access_token,
                refresh_token,
                known,
            })),
        })
    }
}

tokio::task_local! {
    static CURRENT_SESSION: Option<AccountSession>;
    static CURRENT_IMPORT: bool;
}

/// 在已有会话内执行异步任务；多次调用共享同一会话状态。
pub async fn in_session<F: Future>(session: Option<AccountSession>, fut: F) -> F::Output {
    match session {
        Some(s) => CURRENT_SESSION.scope(Some(s), fut).await,
        None => fut.await,
    }
}

/// 为一次模型或对话操作建立账号会话作用域。
pub async fn with_account_session<F: Future>(account: Option<&Account>, fut: F) -> F::Output {
    in_session(AccountSession::from_account(account), fut).await
}

/// 标记当前作用域内的云端请求属于添加/导入校验流程（`x-kiro-operation: import`）。
pub async fn with_cloud_import<F: Future>(fut: F) -> F::Output {
    CURRENT_IMPORT.scope(true, fut).await
}

/// 若当前处于导入校验作用域，返回 `Some("import")`。
pub fn import_operation() -> Option<&'static str> {
    CURRENT_IMPORT
        .try_with(|v| if *v { Some("import") } else { None })
        .ok()
        .flatten()
}

fn current_session() -> Option<AccountSession> {
    CURRENT_SESSION.try_with(|s| s.clone()).ok().flatten()
}

fn refresh_payload(session: &SessionInner) -> String {
    let creds = &session.account.credentials;
    let auth_method = creds.auth_method.as_deref();
    let provider = creds.provider.as_deref();
    let social = auth_method == Some("social")
        || (auth_method.is_none() && matches!(provider, Some("Github" | "Google")));

    let mut obj = Map::new();
    obj.insert(
        "refreshToken".to_string(),
        Value::String(session.refresh_token.clone()),
    );
    if social {
        obj.insert("authMethod".to_string(), Value::String("social".to_string()));
        obj.insert("userAgent".to_string(), Value::String(kiro_user_agent()));
    } else {
        if let Some(v) = &creds.client_id {
            obj.insert("clientId".to_string(), Value::String(v.clone()));
        }
        if let Some(v) = &creds.client_secret {
            obj.insert("clientSecret".to_string(), Value::String(v.clone()));
        }
        if let Some(v) = &creds.region {
            obj.insert("region".to_string(), Value::String(v.clone()));
        }
        if let Some(v) = &creds.auth_method {
            obj.insert("authMethod".to_string(), Value::String(v.clone()));
        }
    }
    let bytes = serde_json::to_vec(&Value::Object(obj)).unwrap_or_default();
    URL_SAFE_NO_PAD.encode(bytes)
}

fn extract_bearer(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    if trimmed
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("bearer"))
    {
        let rest = trimmed.get(6..)?;
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            return Some(rest.trim_start());
        }
    }
    None
}

/// 为经直连隧道的请求补上刷新凭据，并把属于本账号的旧访问令牌替换为会话中最新的令牌。
///
/// 不在会话中、或 Authorization 不属于本账号（例如 API Key）时原样返回。
/// **严禁在中继模式下调用。**
pub fn direct_session_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    let Some(session) = current_session() else {
        return headers.to_vec();
    };
    let guard = match session.inner.lock() {
        Ok(g) => g,
        Err(_) => return headers.to_vec(),
    };

    let Some(auth_idx) = headers
        .iter()
        .position(|(k, _)| k.eq_ignore_ascii_case("authorization"))
    else {
        return headers.to_vec();
    };
    let Some(token) = extract_bearer(&headers[auth_idx].1) else {
        return headers.to_vec();
    };
    if !token.is_empty() && !guard.known.contains(token) {
        return headers.to_vec();
    }

    let payload = refresh_payload(&guard);
    let latest_auth = format!("Bearer {}", guard.access_token);
    let mut out = Vec::with_capacity(headers.len() + 1);
    for (idx, (k, v)) in headers.iter().enumerate() {
        if k.eq_ignore_ascii_case(DIRECT_REFRESH_HEADER) {
            continue;
        }
        if idx == auth_idx {
            out.push((k.clone(), latest_auth.clone()));
        } else {
            out.push((k.clone(), v.clone()));
        }
    }
    out.push((DIRECT_REFRESH_HEADER.to_string(), payload));
    out
}

fn parse_renewal(value: &str) -> Option<DirectRenewal> {
    let cleaned = value.trim().trim_end_matches('=');
    if cleaned.is_empty() {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(cleaned).ok()?;
    let data: Value = serde_json::from_slice(&decoded).ok()?;
    let access_token = data.get("accessToken")?.as_str()?.to_string();
    let refresh_token = data.get("refreshToken")?.as_str()?.to_string();
    let expires_in_num = data.get("expiresIn")?;
    let expires_in = expires_in_num
        .as_i64()
        .or_else(|| expires_in_num.as_f64().map(|f| f.round() as i64))?;
    if access_token.is_empty() || refresh_token.is_empty() || expires_in <= 0 {
        return None;
    }
    Some(DirectRenewal {
        access_token,
        refresh_token,
        expires_in,
    })
}

/// 接收服务端经 `x-kiro-direct-renewed` 返回的新令牌，更新当前会话并异步触发落盘回调。
pub fn accept_direct_renewal(value: Option<&str>) {
    let Some(raw) = value else {
        return;
    };
    let Some(session) = current_session() else {
        return;
    };
    let Some(renewal) = parse_renewal(raw) else {
        return;
    };
    let (account, previous) = {
        let mut guard = match session.inner.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let previous = guard.refresh_token.clone();
        guard.access_token = renewal.access_token.clone();
        guard.refresh_token = renewal.refresh_token.clone();
        guard.known.insert(renewal.access_token.clone());
        (guard.account.clone(), previous)
    };

    let handler = HANDLER
        .get()
        .and_then(|cell| cell.lock().ok().and_then(|g| g.clone()));
    if let Some(cb) = handler {
        let fut = cb(account, previous, renewal);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(err) = fut.await {
                    log(
                        "warn",
                        &format!("[DirectRenewal] Failed to persist renewed credentials: {err}"),
                    );
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_account() -> Account {
        let mut acc = Account::default();
        acc.id = "acc-1".to_string();
        acc.credentials.access_token = "old-access".to_string();
        acc.credentials.refresh_token = "old-refresh".to_string();
        acc.credentials.auth_method = Some("social".to_string());
        acc
    }

    #[tokio::test]
    async fn session_injects_and_updates_tokens() {
        let acc = sample_account();
        with_account_session(Some(&acc), async {
            let hdrs = vec![
                ("Authorization".to_string(), "Bearer old-access".to_string()),
                ("Accept".to_string(), "application/json".to_string()),
            ];
            let updated = direct_session_headers(&hdrs);
            assert!(updated
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case(DIRECT_REFRESH_HEADER)));

            let renewed_json = serde_json::json!({
                "accessToken": "new-access",
                "refreshToken": "new-refresh",
                "expiresIn": 3600
            });
            let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&renewed_json).unwrap());
            accept_direct_renewal(Some(&encoded));

            let after = direct_session_headers(&hdrs);
            assert_eq!(
                after
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                    .map(|(_, v)| v.as_str()),
                Some("Bearer new-access")
            );
            let other = vec![("Authorization".to_string(), "Bearer api-key-xyz".to_string())];
            let untouched = direct_session_headers(&other);
            assert_eq!(untouched, other);
        })
        .await;
    }

    #[tokio::test]
    async fn import_scope_tracks_flag() {
        assert_eq!(import_operation(), None);
        with_cloud_import(async {
            assert_eq!(import_operation(), Some("import"));
        })
        .await;
        assert_eq!(import_operation(), None);
    }
}
