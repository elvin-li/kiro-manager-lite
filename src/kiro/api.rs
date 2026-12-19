use crate::kiro::endpoints::{
    aws_invocation_id, code_whisperer_endpoint, kiro_amz_user_agent, kiro_user_agent,
    oidc_endpoint, q_endpoint, q_fallback_endpoint, AWS_SINGLE_ATTEMPT_HEADERS, KIRO_AUTH_BASE,
    KIRO_PORTAL_BASE,
};
use crate::logging::log;
use crate::net::http_request;
use crate::types::{
    normalize_subscription_type, AccountSubscription, AccountUsage, BonusUsage, ResourceDetail,
    DEFAULT_REGION,
};
use crate::utils::{now_ms, truncate_chars};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock, RwLock};

static USAGE_API_TYPE: OnceLock<RwLock<String>> = OnceLock::new();
static FALLBACK_FIRST: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
const FALLBACK_MEMORY_MAX: usize = 5000;

fn usage_api_type_lock() -> &'static RwLock<String> {
    USAGE_API_TYPE.get_or_init(|| RwLock::new("rest".to_string()))
}

fn fallback_first_lock() -> &'static Mutex<HashSet<String>> {
    FALLBACK_FIRST.get_or_init(|| Mutex::new(HashSet::new()))
}

pub fn set_usage_api_type(kind: &str) {
    let val = if kind == "cbor" { "cbor" } else { "rest" };
    *usage_api_type_lock().write().unwrap() = val.to_string();
}

fn get_usage_api_type() -> String {
    usage_api_type_lock().read().unwrap().clone()
}

pub(crate) fn cbor_to_json(val: ciborium::value::Value) -> Value {
    use ciborium::value::Value as CV;
    match val {
        CV::Null => Value::Null,
        CV::Bool(b) => Value::Bool(b),
        CV::Integer(i) => {
            let n: i128 = i.into();
            if let Ok(u) = u64::try_from(n) {
                Value::Number(u.into())
            } else if let Ok(si) = i64::try_from(n) {
                Value::Number(si.into())
            } else if let Some(num) = serde_json::Number::from_f64(n as f64) {
                Value::Number(num)
            } else {
                Value::String(n.to_string())
            }
        }
        CV::Float(f) => serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        CV::Text(s) => Value::String(s),
        CV::Bytes(b) => Value::String(base64::engine::general_purpose::STANDARD.encode(b)),
        CV::Tag(_, inner) => cbor_to_json(*inner),
        CV::Array(arr) => Value::Array(arr.into_iter().map(cbor_to_json).collect()),
        CV::Map(pairs) => {
            let mut map = Map::new();
            for (k, v) in pairs {
                let key = match k {
                    CV::Text(s) => s,
                    CV::Integer(i) => i128::from(i).to_string(),
                    CV::Bool(b) => b.to_string(),
                    other => serde_json::to_string(&cbor_to_json(other)).unwrap_or_default(),
                };
                map.insert(key, cbor_to_json(v));
            }
            Value::Object(map)
        }
        _ => Value::Null,
    }
}

pub(crate) fn encode_cbor<T: Serialize>(value: &T) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    ciborium::ser::into_writer(value, &mut buf).map_err(|e| e.to_string())?;
    Ok(buf)
}

pub(crate) fn decode_cbor_json(bytes: &[u8]) -> Result<Value, String> {
    let val: ciborium::value::Value =
        ciborium::de::from_reader(bytes).map_err(|e| e.to_string())?;
    Ok(cbor_to_json(val))
}

#[derive(Debug, Clone)]
pub struct TokenRefreshResult {
    pub success: bool,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub expires_in: Option<i64>,
    pub error: Option<String>,
    pub retryable: Option<bool>,
}

fn is_retryable_refresh_status(status: u16) -> bool {
    status == 408 || status == 425 || status == 429 || status >= 500
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRefreshResp {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
}

async fn post_token_refresh(
    url: &str,
    body: Value,
    extra_headers: &[(&str, &str)],
) -> TokenRefreshResult {
    let req_refresh = body
        .get("refreshToken")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let body_bytes = match serde_json::to_vec(&body) {
        Ok(b) => b,
        Err(e) => {
            return TokenRefreshResult {
                success: false,
                access_token: None,
                refresh_token: None,
                expires_in: None,
                error: Some(e.to_string()),
                retryable: None,
            }
        }
    };

    let mut headers: Vec<(&str, &str)> = Vec::with_capacity(1 + extra_headers.len());
    headers.push(("Content-Type", "application/json"));
    headers.extend_from_slice(extra_headers);

    match http_request(url, "POST", &headers, Some(body_bytes), None).await {
        Ok(res) => {
            if !res.ok {
                return TokenRefreshResult {
                    success: false,
                    access_token: None,
                    refresh_token: None,
                    expires_in: None,
                    error: Some(format!("HTTP {}: {}", res.status, res.text())),
                    retryable: Some(is_retryable_refresh_status(res.status)),
                };
            }
            match res.json::<RawRefreshResp>() {
                Ok(data) => TokenRefreshResult {
                    success: true,
                    access_token: Some(data.access_token),
                    refresh_token: data
                        .refresh_token
                        .filter(|s| !s.is_empty())
                        .or(Some(req_refresh)),
                    expires_in: data.expires_in,
                    error: None,
                    retryable: None,
                },
                Err(e) => TokenRefreshResult {
                    success: false,
                    access_token: None,
                    refresh_token: None,
                    expires_in: None,
                    error: Some(e),
                    retryable: None,
                },
            }
        }
        Err(e) => TokenRefreshResult {
            success: false,
            access_token: None,
            refresh_token: None,
            expires_in: None,
            error: Some(e),
            retryable: None,
        },
    }
}

pub async fn refresh_token_by_method(
    refresh_token: &str,
    client_id: &str,
    client_secret: &str,
    region: &str,
    auth_method: Option<&str>,
) -> TokenRefreshResult {
    if auth_method == Some("social") {
        let ua = kiro_user_agent();
        let url = format!("{KIRO_AUTH_BASE}/refreshToken");
        let body = serde_json::json!({ "refreshToken": refresh_token });
        return post_token_refresh(&url, body, &[("User-Agent", ua.as_str())]).await;
    }

    let reg = if region.is_empty() {
        DEFAULT_REGION
    } else {
        region
    };
    let url = format!("{}/token", oidc_endpoint(reg));
    let body = serde_json::json!({
        "clientId": client_id,
        "clientSecret": client_secret,
        "refreshToken": refresh_token,
        "grantType": "refresh_token",
    });
    post_token_refresh(&url, body, &[]).await
}

async fn cbor_request<T: serde::de::DeserializeOwned>(
    operation: &str,
    body: &Value,
    access_token: &str,
    idp: &str,
    extra_headers: &[(&str, &str)],
) -> Result<T, String> {
    let encoded = encode_cbor(body)?;
    let url = format!("{KIRO_PORTAL_BASE}/{operation}");
    let inv_id = aws_invocation_id();
    let amz_ua = kiro_amz_user_agent();
    let auth_header = format!("Bearer {access_token}");
    let cookie_header = format!("Idp={idp}; AccessToken={access_token}");

    let mut headers: Vec<(&str, &str)> = vec![
        ("accept", "application/cbor"),
        ("content-type", "application/cbor"),
        ("smithy-protocol", "rpc-v2-cbor"),
        ("amz-sdk-invocation-id", inv_id.as_str()),
        ("x-amz-user-agent", amz_ua.as_str()),
        ("authorization", auth_header.as_str()),
        ("cookie", cookie_header.as_str()),
    ];
    headers.extend_from_slice(AWS_SINGLE_ATTEMPT_HEADERS);
    headers.extend_from_slice(extra_headers);

    let res = http_request(&url, "POST", &headers, Some(encoded), None).await?;
    log(
        "debug",
        &format!("[KiroApi] CBOR {operation} {idp} → {}", res.status),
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

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInfoResponse {
    pub email: Option<String>,
    pub user_id: Option<String>,
    pub idp: Option<String>,
    pub status: Option<String>,
}

pub async fn get_user_info(access_token: &str, idp: &str) -> Result<UserInfoResponse, String> {
    let body = serde_json::json!({ "origin": "KIRO_IDE" });
    cbor_request("GetUserInfo", &body, access_token, idp, &[]).await
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RawFreeTrial {
    pub current_usage: Option<f64>,
    pub current_usage_with_precision: Option<f64>,
    pub usage_limit: Option<f64>,
    pub usage_limit_with_precision: Option<f64>,
    pub free_trial_status: Option<String>,
    pub free_trial_expiry: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RawBonus {
    pub bonus_code: Option<String>,
    pub bonus_type: Option<String>,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub current_usage: Option<f64>,
    pub current_usage_with_precision: Option<f64>,
    pub usage_limit: Option<f64>,
    pub usage_limit_with_precision: Option<f64>,
    pub expires_at: Option<Value>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RawBreakdown {
    #[serde(rename = "type")]
    pub breakdown_type: Option<String>,
    pub resource_type: Option<String>,
    pub display_name: Option<String>,
    pub display_name_plural: Option<String>,
    pub current_usage: Option<f64>,
    pub current_usage_with_precision: Option<f64>,
    pub usage_limit: Option<f64>,
    pub usage_limit_with_precision: Option<f64>,
    pub currency: Option<String>,
    pub unit: Option<String>,
    pub overage_rate: Option<f64>,
    pub overage_cap: Option<f64>,
    pub free_trial_info: Option<RawFreeTrial>,
    pub free_trial_usage: Option<RawFreeTrial>,
    pub bonuses: Option<Vec<RawBonus>>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionInfoRaw {
    pub subscription_title: Option<String>,
    pub subscription_type: Option<String>,
    #[serde(rename = "type")]
    pub sub_type: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OverageConfigRaw {
    pub overage_enabled: Option<bool>,
    pub overage_status: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UsageUserInfoRaw {
    pub email: Option<String>,
    pub user_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UsageResponse {
    pub usage_breakdown_list: Option<Vec<RawBreakdown>>,
    pub next_date_reset: Option<Value>,
    pub subscription_info: Option<SubscriptionInfoRaw>,
    pub overage_configuration: Option<OverageConfigRaw>,
    pub overage_settings: Option<OverageConfigRaw>,
    pub user_info: Option<UsageUserInfoRaw>,
}

fn to_iso(value: Option<&Value>) -> Option<String> {
    let val = value?;
    match val {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => {
            let secs = n.as_f64()?;
            let ms = (secs * 1000.0).round() as i64;
            chrono::DateTime::from_timestamp_millis(ms)
                .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        }
        _ => None,
    }
}

fn remember_endpoint(access_token: &str, used_fallback: bool) {
    let mut g = fallback_first_lock().lock().unwrap();
    if used_fallback {
        if g.len() >= FALLBACK_MEMORY_MAX {
            g.clear();
        }
        g.insert(access_token.to_string());
    } else {
        g.remove(access_token);
    }
}

fn is_non_fallback_403(body: &str) -> bool {
    let lower = body.to_lowercase();
    lower.contains("profilearn")
        || lower.contains("profile_arn")
        || lower.contains("profile arn")
        || lower.contains("suspend")
        || lower.contains("banned")
        || lower.contains("token expired")
        || lower.contains("token has expired")
        || lower.contains("expired token")
}

pub async fn rest_get_usage_limits(
    access_token: &str,
    profile_arn: Option<&str>,
    region: Option<&str>,
) -> Result<UsageResponse, String> {
    let path = {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("origin", "AI_EDITOR");
        query.append_pair("resourceType", "AGENTIC_REQUEST");
        query.append_pair("isEmailRequired", "true");
        if let Some(arn) = profile_arn.filter(|s| !s.is_empty()) {
            query.append_pair("profileArn", arn);
        }
        format!("/getUsageLimits?{}", query.finish())
    };

    let auth = format!("Bearer {access_token}");
    let ua = kiro_user_agent();
    let amz_ua = kiro_amz_user_agent();
    let headers = [
        ("Accept", "application/json"),
        ("Authorization", auth.as_str()),
        ("User-Agent", ua.as_str()),
        ("x-amz-user-agent", amz_ua.as_str()),
    ];

    let primary = q_endpoint(region);
    let fallback = q_fallback_endpoint(region);
    let prefer_fallback = fallback_first_lock().lock().unwrap().contains(access_token);
    let (first, second) = if prefer_fallback {
        (fallback.as_str(), primary.as_str())
    } else {
        (primary.as_str(), fallback.as_str())
    };

    let mut res = http_request(&format!("{first}{path}"), "GET", &headers, None, None).await?;
    let mut failure = if res.ok {
        String::new()
    } else {
        truncate_chars(&res.text(), 300)
    };
    if res.status == 403 && !is_non_fallback_403(&failure) {
        log(
            "warn",
            &format!("[KiroApi] REST getUsageLimits {first} 403，改用 {second}"),
        );
        res = http_request(&format!("{second}{path}"), "GET", &headers, None, None).await?;
        if res.ok {
            remember_endpoint(access_token, second == fallback);
        } else {
            failure = truncate_chars(&res.text(), 300);
        }
    } else if res.ok {
        remember_endpoint(access_token, first == fallback);
    }

    if !res.ok {
        log(
            "warn",
            &format!("[KiroApi] REST getUsageLimits → {}: {failure}", res.status),
        );
        return Err(format!("HTTP {}: {failure}", res.status));
    }

    log(
        "debug",
        &format!("[KiroApi] REST getUsageLimits → {}", res.status),
    );
    res.json::<UsageResponse>()
}

/// 门户 CBOR 用量查询不使用 profileArn；仅当启用 cbor 且非 401/403（非封禁）时返回结果
pub async fn get_portal_usage_if_enabled(
    access_token: &str,
    idp: &str,
) -> Result<Option<UsageResponse>, String> {
    if get_usage_api_type() != "cbor" {
        return Ok(None);
    }
    let body = serde_json::json!({
        "isEmailRequired": true,
        "origin": "KIRO_IDE"
    });
    match cbor_request::<UsageResponse>("GetUserUsageAndLimits", &body, access_token, idp, &[]).await
    {
        Ok(res) => Ok(Some(res)),
        Err(msg) => {
            if (msg.starts_with("HTTP 401") || msg.starts_with("HTTP 403")) && !is_banned_error(&msg)
            {
                Ok(None)
            } else {
                Err(msg)
            }
        }
    }
}

pub async fn get_usage_and_limits(
    access_token: &str,
    idp: &str,
    profile_arn: Option<&str>,
    region: Option<&str>,
) -> Result<UsageResponse, String> {
    if let Some(portal) = get_portal_usage_if_enabled(access_token, idp).await? {
        return Ok(portal);
    }
    rest_get_usage_limits(access_token, profile_arn, region).await
}

/// 用 Kiro API Key（ksk_）调用网页门户的 GetUserUsageAndLimits CBOR 接口
pub async fn get_api_key_portal_usage(api_key: &str) -> Result<Value, String> {
    let body = serde_json::json!({
        "isEmailRequired": true,
        "origin": "KIRO_IDE"
    });
    cbor_request::<Value>(
        "GetUserUsageAndLimits",
        &body,
        api_key,
        "BuilderId",
        &[("tokentype", "API_KEY")],
    )
    .await
}

#[derive(Deserialize)]
struct ListProfilesResp {
    profiles: Option<Vec<ProfileItem>>,
}

#[derive(Deserialize)]
struct ProfileItem {
    arn: Option<String>,
}

/// 查询可用 profileArn 并保留失败原因（供 profile_arn 缓存与重试逻辑使用）
pub async fn list_available_profiles_checked(
    access_token: &str,
    region: Option<&str>,
) -> Result<Vec<String>, String> {
    let url = format!("{}/ListAvailableProfiles", code_whisperer_endpoint(region));
    let auth = format!("Bearer {access_token}");
    let ua = kiro_user_agent();
    let amz_ua = kiro_amz_user_agent();
    let inv_id = aws_invocation_id();
    let mut headers = vec![
        ("Content-Type", "application/json"),
        ("Authorization", auth.as_str()),
        ("User-Agent", ua.as_str()),
        ("x-amz-user-agent", amz_ua.as_str()),
        ("amz-sdk-invocation-id", inv_id.as_str()),
    ];
    headers.extend_from_slice(AWS_SINGLE_ATTEMPT_HEADERS);

    let res = http_request(&url, "POST", &headers, Some(b"{}".to_vec()), None).await?;
    if !res.ok {
        return Err(format!("ListAvailableProfiles HTTP {}", res.status));
    }
    let data = res.json::<ListProfilesResp>()?;
    Ok(data
        .profiles
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| p.arn.filter(|s| !s.is_empty()))
        .collect())
}

pub async fn list_available_profiles(access_token: &str, region: Option<&str>) -> Vec<String> {
    list_available_profiles_checked(access_token, region)
        .await
        .unwrap_or_default()
}

pub fn is_auth_scope_error(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("403")
        || m.contains("401")
        || m.contains("not authorized")
        || m.contains("invalid token")
        || m.contains("bearer token")
        || m.contains("accessdenied")
}

#[derive(Debug, Clone)]
pub struct ParsedUsage {
    pub email: Option<String>,
    pub user_id: Option<String>,
    pub usage: AccountUsage,
    pub subscription: AccountSubscription,
}

fn is_dropped_bonus_status(status: Option<&str>) -> bool {
    let Some(s) = status else {
        return false;
    };
    matches!(
        s.to_uppercase().as_str(),
        "EXPIRED" | "REVOKED" | "CANCELLED" | "CANCELED"
    )
}

pub fn parse_usage_response(res: &UsageResponse) -> ParsedUsage {
    let list = res.usage_breakdown_list.as_deref().unwrap_or(&[]);
    let credit = list
        .iter()
        .find(|b| {
            b.resource_type
                .as_deref()
                .or(b.breakdown_type.as_deref())
                == Some("CREDIT")
                || b.display_name.as_deref() == Some("Credits")
        })
        .or_else(|| list.first());

    let base_limit = credit
        .and_then(|c| c.usage_limit_with_precision.or(c.usage_limit))
        .unwrap_or(0.0);
    let base_current = credit
        .and_then(|c| c.current_usage_with_precision.or(c.current_usage))
        .unwrap_or(0.0);

    let trial = credit.and_then(|c| c.free_trial_info.as_ref().or(c.free_trial_usage.as_ref()));
    let mut free_trial_limit = 0.0;
    let mut free_trial_current = 0.0;
    let mut free_trial_expiry = None;
    if let Some(t) = trial {
        if t.free_trial_status.as_deref() == Some("ACTIVE") {
            free_trial_limit = t.usage_limit_with_precision.or(t.usage_limit).unwrap_or(0.0);
            free_trial_current = t
                .current_usage_with_precision
                .or(t.current_usage)
                .unwrap_or(0.0);
            free_trial_expiry = to_iso(t.free_trial_expiry.as_ref());
        }
    }

    let mut bonuses = Vec::new();
    let mut bonus_limit = 0.0;
    let mut bonus_current = 0.0;
    if let Some(raw_bonuses) = credit.and_then(|c| c.bonuses.as_ref()) {
        for b in raw_bonuses {
            if is_dropped_bonus_status(b.status.as_deref()) {
                continue;
            }
            let current = b
                .current_usage_with_precision
                .or(b.current_usage)
                .unwrap_or(0.0);
            let limit = b
                .usage_limit_with_precision
                .or(b.usage_limit)
                .unwrap_or(0.0);
            bonus_current += current;
            bonus_limit += limit;
            bonuses.push(BonusUsage {
                code: b.bonus_code.clone().unwrap_or_default(),
                name: b.display_name.clone().unwrap_or_default(),
                bonus_type: b.bonus_type.clone().filter(|s| !s.is_empty()),
                description: b.description.clone().filter(|s| !s.is_empty()),
                current,
                limit,
                expires_at: to_iso(b.expires_at.as_ref()),
                extra: Map::new(),
            });
        }
    }

    let limit = base_limit + free_trial_limit + bonus_limit;
    let current = base_current + free_trial_current + bonus_current;
    let next_reset_date = to_iso(res.next_date_reset.as_ref());

    let mut expires_at = None;
    let mut days_remaining = None;
    if let Some(ref next_iso) = next_reset_date {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(next_iso) {
            let exp_ms = dt.timestamp_millis();
            expires_at = Some(exp_ms);
            let diff = exp_ms - now_ms();
            let days = if diff <= 0 {
                0
            } else {
                (diff + 86_400_000 - 1) / 86_400_000
            };
            days_remaining = Some(days);
        }
    }

    let title = res
        .subscription_info
        .as_ref()
        .and_then(|s| s.subscription_title.as_deref())
        .filter(|s| !s.is_empty())
        .unwrap_or("Free")
        .to_string();

    let overage_enabled = res
        .overage_configuration
        .as_ref()
        .map(|o| o.overage_status.as_deref() == Some("ENABLED") || o.overage_enabled == Some(true))
        .unwrap_or(false)
        || res
            .overage_settings
            .as_ref()
            .map(|o| o.overage_status.as_deref() == Some("ENABLED"))
            .unwrap_or(false);

    let resource_detail = credit.map(|c| ResourceDetail {
        resource_type: c.resource_type.clone().or_else(|| c.breakdown_type.clone()),
        display_name: c.display_name.clone(),
        display_name_plural: c.display_name_plural.clone(),
        currency: c.currency.clone(),
        unit: c.unit.clone(),
        overage_rate: c.overage_rate,
        overage_cap: c.overage_cap,
        overage_enabled: Some(overage_enabled),
        extra: Map::new(),
    });

    ParsedUsage {
        email: res.user_info.as_ref().and_then(|u| u.email.clone()),
        user_id: res.user_info.as_ref().and_then(|u| u.user_id.clone()),
        usage: AccountUsage {
            current,
            limit,
            percent_used: if limit > 0.0 { current / limit } else { 0.0 },
            last_updated: now_ms(),
            base_limit: Some(base_limit),
            base_current: Some(base_current),
            free_trial_limit: Some(free_trial_limit),
            free_trial_current: Some(free_trial_current),
            free_trial_expiry,
            bonuses: Some(bonuses),
            next_reset_date,
            resource_detail,
            extra: Map::new(),
        },
        subscription: AccountSubscription {
            sub_type: normalize_subscription_type(&title),
            title: Some(title),
            raw_type: res.subscription_info.as_ref().and_then(|s| {
                s.subscription_type
                    .clone()
                    .or_else(|| s.sub_type.clone())
            }),
            expires_at,
            days_remaining,
            extra: Map::new(),
        },
    }
}

pub fn is_banned_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    message.contains("AccountSuspended")
        || message.contains("423")
        || lower.contains("temporarily_suspended")
        || lower.contains("temporarily suspended")
}
