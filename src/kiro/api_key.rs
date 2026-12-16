use crate::accounts::refresh_account_token;
use crate::kiro::api::{is_auth_scope_error, list_available_profiles};
use crate::kiro::auth::{
    is_social_login, KIRO_BUILDER_ID_PLACEHOLDER_ARN, KIRO_SOCIAL_PROFILE_ARN,
};
use crate::kiro::endpoints::{
    aws_invocation_id, kiro_amz_user_agent, kiro_user_agent, service_region,
    AWS_SINGLE_ATTEMPT_HEADERS,
};
use crate::logging::log;
use crate::net::http_request;
use crate::types::{
    Account, AccountApiKeyItem, AccountApiKeyList, CreateApiKeyResult, DeleteApiKeyResult,
    RefreshTokenResult, DEFAULT_REGION,
};
use crate::utils::{now_ms, truncate_chars};
use serde_json::{Map, Value};

const SERVICE: &str = "KiroControlPlaneBearerService";

fn management_base(region: Option<&str>) -> String {
    format!("https://management.{}.kiro.dev", service_region(region))
}

fn auth_headers(access_token: &str, target: &str) -> Vec<(String, String)> {
    let mut out = vec![
        ("Accept".to_string(), "*/*".to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Authorization".to_string(), format!("Bearer {access_token}")),
        ("x-amz-target".to_string(), format!("{SERVICE}.{target}")),
        ("User-Agent".to_string(), kiro_user_agent()),
        ("x-amz-user-agent".to_string(), kiro_amz_user_agent()),
        ("amz-sdk-invocation-id".to_string(), aws_invocation_id()),
    ];
    for (k, v) in AWS_SINGLE_ATTEMPT_HEADERS {
        out.push(((*k).to_string(), (*v).to_string()));
    }
    out
}

async fn call_control_plane(
    target: &str,
    access_token: &str,
    body: &Value,
    region: Option<&str>,
) -> Result<Value, String> {
    let url = format!("{}/", management_base(region));
    let hdrs = auth_headers(access_token, target);
    let hdr_refs: Vec<(&str, &str)> = hdrs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let body_bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
    let res = http_request(&url, "POST", &hdr_refs, Some(body_bytes), None).await?;
    if !res.ok {
        let text = truncate_chars(&res.text(), 300);
        log(
            "warn",
            &format!("[KiroApiKey] {target} → {}: {text}", res.status),
        );
        return Err(format!("HTTP {}: {text}", res.status));
    }
    log("debug", &format!("[KiroApiKey] {target} → {}", res.status));
    res.json::<Value>()
}

async fn arn_candidates(account: &Account, access_token: &str) -> Vec<Option<String>> {
    let auth_method = account.credentials.auth_method.as_deref();
    let provider = account.credentials.provider.as_deref();
    let region = account.credentials.region.as_deref();

    let mut out: Vec<Option<String>> = Vec::new();
    let mut push = |arn: Option<&str>| {
        if let Some(a) = arn.filter(|s| !s.is_empty()) {
            let opt = Some(a.to_string());
            if !out.contains(&opt) {
                out.push(opt);
            }
        }
    };

    push(account.profile_arn.as_deref());
    push(account.credentials.profile_arn.as_deref());

    if is_social_login(auth_method, provider) {
        push(Some(KIRO_SOCIAL_PROFILE_ARN));
    } else if provider == Some("Enterprise") {
        let profiles = list_available_profiles(access_token, region).await;
        for arn in &profiles {
            push(Some(arn.as_str()));
        }
        push(Some(KIRO_BUILDER_ID_PLACEHOLDER_ARN));
    } else {
        push(Some(KIRO_BUILDER_ID_PLACEHOLDER_ARN));
    }

    if out.is_empty() {
        out.push(None);
    }
    out
}

struct InvokeOutcome {
    payload: Value,
    region: String,
    profile_arn: Option<String>,
    refreshed: Option<RefreshTokenResult>,
}

async fn invoke_with_account(
    account: &Account,
    target: &str,
    extra_body: Map<String, Value>,
) -> Result<InvokeOutcome, String> {
    let region = account
        .credentials
        .region
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_REGION)
        .to_string();
    let mut access_token = account.credentials.access_token.clone();
    let mut refreshed: Option<RefreshTokenResult> = None;

    if access_token.is_empty() && account.credentials.refresh_token.is_empty() {
        return Err("账号缺少凭证".to_string());
    }

    if access_token.is_empty() {
        let r = refresh_account_token(account).await?;
        access_token = r.access_token.clone();
        refreshed = Some(r);
    }

    let candidates = arn_candidates(account, &access_token).await;
    let mut last_error: Option<String> = None;
    let mut retried_with_new_token = false;

    for candidate in candidates {
        let mut body_map = extra_body.clone();
        if let Some(ref arn) = candidate {
            body_map.insert("profileArn".to_string(), Value::String(arn.clone()));
        }
        let body = Value::Object(body_map);

        match call_control_plane(target, &access_token, &body, Some(&region)).await {
            Ok(payload) => {
                return Ok(InvokeOutcome {
                    payload,
                    region,
                    profile_arn: candidate,
                    refreshed,
                });
            }
            Err(msg) => {
                if msg.contains("401")
                    && !retried_with_new_token
                    && !account.credentials.refresh_token.is_empty()
                {
                    retried_with_new_token = true;
                    let r = refresh_account_token(account).await?;
                    access_token = r.access_token.clone();
                    refreshed = Some(r);

                    match call_control_plane(target, &access_token, &body, Some(&region)).await {
                        Ok(payload) => {
                            return Ok(InvokeOutcome {
                                payload,
                                region,
                                profile_arn: candidate,
                                refreshed,
                            });
                        }
                        Err(retry_msg) => {
                            if !is_auth_scope_error(&retry_msg) {
                                return Err(retry_msg);
                            }
                            last_error = Some(retry_msg);
                            continue;
                        }
                    }
                }

                if !is_auth_scope_error(&msg) {
                    return Err(msg);
                }
                last_error = Some(msg);
            }
        }
    }

    Err(last_error.unwrap_or_else(|| "调用 Kiro 控制面失败".to_string()))
}

fn pick_raw_key(payload: &Value) -> String {
    let Some(obj) = payload.as_object() else {
        return String::new();
    };
    for field in ["rawKey", "apiKey", "apiKeyValue", "secretKey", "value"] {
        if let Some(val) = obj.get(field).and_then(|v| v.as_str()) {
            if val.starts_with("ksk_") {
                return val.to_string();
            }
        }
    }
    String::new()
}

fn as_non_empty_str(val: Option<&Value>) -> Option<String> {
    val.and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn to_millis(val: Option<&Value>) -> i64 {
    let Some(v) = val else {
        return 0;
    };
    let num = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse::<f64>().ok(),
        _ => None,
    };
    let Some(seconds) = num else {
        return 0;
    };
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    if seconds > 1e12 {
        seconds.round() as i64
    } else {
        (seconds * 1000.0).round() as i64
    }
}

fn normalize_item(raw: &Value) -> Option<AccountApiKeyItem> {
    let obj = raw.as_object()?;
    let key_id = as_non_empty_str(obj.get("keyId")).or_else(|| as_non_empty_str(obj.get("id")));
    let key_prefix = as_non_empty_str(obj.get("keyPrefix"))
        .or_else(|| as_non_empty_str(obj.get("prefix")))
        .unwrap_or_default();
    if key_id.is_none() && key_prefix.is_empty() {
        return None;
    }
    Some(AccountApiKeyItem {
        key_id: key_id.unwrap_or_else(|| key_prefix.clone()),
        label: as_non_empty_str(obj.get("label")).unwrap_or_default(),
        key_prefix,
        created_at: to_millis(obj.get("createdAt")),
    })
}

pub async fn create_account_api_key(
    account: &Account,
    label: &str,
) -> Result<CreateApiKeyResult, String> {
    let name = label.trim();
    if name.is_empty() {
        return Err("密钥名称不能为空".to_string());
    }
    if name.chars().count() > 64 {
        return Err("密钥名称不能超过 64 个字符".to_string());
    }

    let mut extra = Map::new();
    extra.insert("label".to_string(), Value::String(name.to_string()));
    let outcome = invoke_with_account(account, "CreateApiKey", extra).await?;

    let api_key = pick_raw_key(&outcome.payload);
    if api_key.is_empty() {
        log(
            "warn",
            "[KiroApiKey] CreateApiKey 返回 200 但未能识别 rawKey 字段",
        );
        return Err("上游返回成功但没有可识别的完整 API Key，请稍后重试".to_string());
    }
    let prefix = as_non_empty_str(outcome.payload.get("keyPrefix"));
    if let Some(ref p) = prefix {
        if api_key.len() <= p.len() {
            log(
                "warn",
                "[KiroApiKey] CreateApiKey 返回的疑似前缀而非完整 Key",
            );
            return Err("上游只返回了 Key 前缀，没有完整明文，请稍后重试".to_string());
        }
    }
    log("info", "[KiroApiKey] 已生成 1 个 API Key");

    let created_at = to_millis(outcome.payload.get("createdAt"));
    Ok(CreateApiKeyResult {
        api_key,
        label: as_non_empty_str(outcome.payload.get("label"))
            .unwrap_or_else(|| name.to_string()),
        api_key_id: as_non_empty_str(outcome.payload.get("keyId")),
        key_prefix: prefix,
        created_at: if created_at > 0 { created_at } else { now_ms() },
        region: outcome.region,
        profile_arn: outcome.profile_arn,
        refreshed: outcome.refreshed,
    })
}

pub async fn delete_account_api_key(
    account: &Account,
    key_id: &str,
) -> Result<DeleteApiKeyResult, String> {
    let id = key_id.trim();
    if id.is_empty() {
        return Err("缺少要删除的 keyId".to_string());
    }
    let mut extra = Map::new();
    extra.insert("keyId".to_string(), Value::String(id.to_string()));
    let outcome = invoke_with_account(account, "DeleteApiKey", extra).await?;
    log("info", "[KiroApiKey] 已删除 1 个 API Key");
    Ok(DeleteApiKeyResult {
        key_id: id.to_string(),
        refreshed: outcome.refreshed,
    })
}

pub async fn list_account_api_keys(account: &Account) -> Result<AccountApiKeyList, String> {
    let outcome = invoke_with_account(account, "ListApiKeys", Map::new()).await?;
    let mut keys: Vec<AccountApiKeyItem> = outcome
        .payload
        .get("keys")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(normalize_item).collect())
        .unwrap_or_default();
    keys.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(AccountApiKeyList {
        keys,
        region: outcome.region,
        refreshed: outcome.refreshed,
    })
}
