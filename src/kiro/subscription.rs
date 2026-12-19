use crate::desktop::portal::in_app_chrome_user_agent;
use crate::kiro::api::{decode_cbor_json, encode_cbor};
use crate::kiro::endpoints::{KIRO_PORTAL_BASE, KIRO_PORTAL_ORIGIN};
use crate::logging::log;
use crate::net::http_request;
use crate::types::{Account, SubscriptionEntry, SubscriptionPlan};
use crate::utils::truncate_chars;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tokio::sync::watch;

struct PortalCsrfSession {
    csrf_token: String,
    cookie: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutResult {
    pub url: String,
}

async fn open_csrf_session(account: &Account) -> Result<PortalCsrfSession, String> {
    let access_token = &account.credentials.access_token;
    if access_token.is_empty() {
        return Err("账号缺少 AccessToken，无法查询订阅".to_string());
    }

    let mut parts = vec![
        format!("Idp={}", account.idp),
        format!("AccessToken={access_token}"),
    ];
    if !account.credentials.refresh_token.is_empty() {
        parts.push(format!("RefreshToken={}", account.credentials.refresh_token));
    }
    let auth_cookie = parts.join("; ");
    let ua = in_app_chrome_user_agent();
    let headers = [
        ("accept", "text/html"),
        ("user-agent", ua.as_str()),
        ("cookie", auth_cookie.as_str()),
    ];

    let res = http_request(KIRO_PORTAL_ORIGIN, "GET", &headers, None, None).await?;
    if !res.ok {
        return Err(format!("打开门户首页失败：HTTP {}", res.status));
    }

    let html = res.text();
    static CSRF_RE: OnceLock<Regex> = OnceLock::new();
    let re = CSRF_RE
        .get_or_init(|| Regex::new(r#"<meta name="csrf-token" content="([^"]+)""#).unwrap());
    let csrf_token = re
        .captures(&html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .unwrap_or_default();
    if csrf_token.is_empty() {
        return Err("门户首页没有返回 CSRF token，凭证可能已失效".to_string());
    }

    let user_id = res
        .set_cookies
        .iter()
        .find(|c| c.starts_with("UserId="))
        .and_then(|c| c.split(';').next())
        .map(ToString::to_string)
        .ok_or_else(|| "门户首页没有下发 UserId，凭证可能已失效".to_string())?;

    Ok(PortalCsrfSession {
        csrf_token,
        cookie: format!("{auth_cookie}; {user_id}"),
    })
}

async fn csrf_operation<T: serde::de::DeserializeOwned>(
    operation: &str,
    body: &Value,
    session: &PortalCsrfSession,
) -> Result<T, String> {
    let encoded = encode_cbor(body)?;
    let url = format!("{KIRO_PORTAL_BASE}/{operation}");
    let ua = in_app_chrome_user_agent();
    let headers = [
        ("accept", "application/cbor"),
        ("content-type", "application/cbor"),
        ("smithy-protocol", "rpc-v2-cbor"),
        ("x-csrf-token", session.csrf_token.as_str()),
        ("user-agent", ua.as_str()),
        ("cookie", session.cookie.as_str()),
    ];

    let res = http_request(&url, "POST", &headers, Some(encoded), None).await?;
    log(
        "debug",
        &format!("[KiroSubscription] {operation} → {}", res.status),
    );

    if !res.ok {
        let mut message = format!("HTTP {}", res.status);
        if let Ok(err_val) = decode_cbor_json(&res.body) {
            let typ = err_val
                .get("__type")
                .and_then(|v| v.as_str())
                .and_then(|s| s.rsplit('#').next())
                .unwrap_or("");
            let msg = err_val.get("message").and_then(|v| v.as_str()).unwrap_or("");
            let parts: Vec<&str> = [typ, msg].into_iter().filter(|s| !s.is_empty()).collect();
            if !parts.is_empty() {
                message = format!("HTTP {}: {}", res.status, parts.join(": "));
            }
        } else {
            let text = String::from_utf8_lossy(&res.body);
            if !text.is_empty() {
                message = format!("HTTP {}: {}", res.status, truncate_chars(&text, 200));
            }
        }
        return Err(message);
    }

    let json_val = decode_cbor_json(&res.body)?;
    serde_json::from_value::<T>(json_val).map_err(|e| e.to_string())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPlanPricing {
    amount: Option<f64>,
    currency: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPlanDesc {
    title: Option<String>,
    billing_interval: Option<String>,
    feature_header: Option<String>,
    features: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPlan {
    name: Option<String>,
    q_subscription_type: Option<String>,
    pricing: Option<RawPlanPricing>,
    description: Option<RawPlanDesc>,
}

fn parse_plans(raw: Option<Vec<RawPlan>>) -> Vec<SubscriptionPlan> {
    raw.unwrap_or_default()
        .into_iter()
        .filter_map(|plan| {
            let sub_type = plan.q_subscription_type.filter(|s| !s.is_empty())?;
            let desc = plan.description;
            let pricing = plan.pricing;
            let name = plan.name.unwrap_or_else(|| sub_type.clone());
            let title = desc
                .as_ref()
                .and_then(|d| d.title.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| name.clone());
            Some(SubscriptionPlan {
                name,
                subscription_type: sub_type,
                title,
                amount: pricing.as_ref().and_then(|p| p.amount).unwrap_or(0.0),
                currency: pricing
                    .and_then(|p| p.currency)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "USD".to_string()),
                billing_interval: desc
                    .as_ref()
                    .and_then(|d| d.billing_interval.clone())
                    .unwrap_or_default(),
                feature_header: desc
                    .as_ref()
                    .and_then(|d| d.feature_header.clone())
                    .unwrap_or_default(),
                features: desc.and_then(|d| d.features).unwrap_or_default(),
            })
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManageUrlResp {
    encoded_verification_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlansResp {
    subscription_plans: Option<Vec<RawPlan>>,
    disclaimer: Option<Vec<String>>,
}

async fn try_manage_url(session: &PortalCsrfSession) -> Result<Option<String>, String> {
    match csrf_operation::<ManageUrlResp>(
        "GenerateSubscriptionManagementUrl",
        &serde_json::json!({}),
        session,
    )
    .await
    {
        Ok(res) => Ok(res.encoded_verification_url.filter(|s| !s.is_empty())),
        Err(msg) => {
            if msg.contains("400") && msg.contains("BadRequestException") {
                Ok(None)
            } else {
                Err(msg)
            }
        }
    }
}

type PendingSubMap<T> = HashMap<String, watch::Receiver<Option<Result<T, String>>>>;

fn pending_entries() -> &'static Mutex<PendingSubMap<SubscriptionEntry>> {
    static MAP: OnceLock<Mutex<PendingSubMap<SubscriptionEntry>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pending_plans() -> &'static Mutex<PendingSubMap<Vec<SubscriptionPlan>>> {
    static MAP: OnceLock<Mutex<PendingSubMap<Vec<SubscriptionPlan>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pending_checkouts() -> &'static Mutex<PendingSubMap<CheckoutResult>> {
    static MAP: OnceLock<Mutex<PendingSubMap<CheckoutResult>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn subscription_query_id(account: &Account, scope: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(account.credentials.access_token.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!(
        "{digest}|{}|{}|{}|{scope}",
        account.credentials.region.as_deref().unwrap_or(""),
        account.id,
        account.idp
    )
}

struct SubPendingGuard<'a, T>(&'a Mutex<PendingSubMap<T>>, String);

impl<T> Drop for SubPendingGuard<'_, T> {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

async fn dedupe_query<T, F, Fut>(
    map: &'static Mutex<PendingSubMap<T>>,
    id: String,
    f: F,
) -> Result<T, String>
where
    T: Clone,
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let role = {
        let mut g = map.lock().unwrap();
        if let Some(rx) = g.get(&id) {
            Err(rx.clone())
        } else {
            let (tx, rx) = watch::channel(None);
            g.insert(id.clone(), rx);
            Ok(tx)
        }
    };
    match role {
        Ok(tx) => {
            let _guard = SubPendingGuard(map, id);
            let res = f().await;
            let _ = tx.send(Some(res.clone()));
            res
        }
        Err(mut rx) => loop {
            if let Some(ref val) = *rx.borrow() {
                return val.clone();
            }
            if rx.changed().await.is_err() {
                return Err("订阅查询并发等待中断".to_string());
            }
        },
    }
}

pub async fn get_subscription_entry(account: &Account) -> Result<SubscriptionEntry, String> {
    let id = subscription_query_id(account, "entry");
    dedupe_query(pending_entries(), id, || async {
        let session = open_csrf_session(account).await?;
        if let Some(manage_url) = try_manage_url(&session).await? {
            return Ok(SubscriptionEntry {
                manage_url: Some(manage_url),
                plans: Vec::new(),
                disclaimer: Vec::new(),
            });
        }
        let res: PlansResp = csrf_operation(
            "GetAvailableSubscriptionPlans",
            &serde_json::json!({}),
            &session,
        )
        .await?;
        Ok(SubscriptionEntry {
            manage_url: None,
            plans: parse_plans(res.subscription_plans),
            disclaimer: res.disclaimer.unwrap_or_default(),
        })
    })
    .await
}

pub async fn list_subscription_plans(account: &Account) -> Result<Vec<SubscriptionPlan>, String> {
    let id = subscription_query_id(account, "plans");
    dedupe_query(pending_plans(), id, || async {
        let session = open_csrf_session(account).await?;
        let res: PlansResp = csrf_operation(
            "GetAvailableSubscriptionPlans",
            &serde_json::json!({}),
            &session,
        )
        .await?;
        Ok(parse_plans(res.subscription_plans))
    })
    .await
}

pub async fn create_subscription_checkout(
    account: &Account,
    subscription_type: &str,
    reject_subscribed: bool,
) -> Result<CheckoutResult, String> {
    if subscription_type.is_empty() {
        return Err("缺少订阅类型".to_string());
    }
    let scope = format!("checkout|{subscription_type}|{reject_subscribed}");
    let id = subscription_query_id(account, &scope);
    dedupe_query(pending_checkouts(), id, || async {
        let session = open_csrf_session(account).await?;
        let res: ManageUrlResp = csrf_operation(
            "GenerateSubscriptionManagementUrl",
            &serde_json::json!({ "subscriptionType": subscription_type }),
            &session,
        )
        .await?;
        let url = res
            .encoded_verification_url
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "接口没有返回支付链接".to_string())?;
        if reject_subscribed {
            let origin = url::Url::parse(&url).ok().and_then(|u| {
                if u.scheme() == "https" {
                    u.host_str().map(|h| format!("https://{h}"))
                } else {
                    None
                }
            });
            if origin.as_deref() == Some("https://billing.stripe.com")
                || (origin.as_deref() != Some("https://checkout.stripe.com")
                    && try_manage_url(&session).await?.is_some())
            {
                return Err("该账号已有订阅，不能再生成新的订阅链接".to_string());
            }
        }
        Ok(CheckoutResult { url })
    })
    .await
}
