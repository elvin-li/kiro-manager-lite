pub mod online_login;
pub mod proactive_renewal;
pub mod refresh_log;
pub mod scheduler;
pub mod usage_history;

use crate::kiro::api::{
    get_portal_usage_if_enabled, get_user_info, is_auth_scope_error, is_banned_error,
    list_available_profiles, parse_usage_response, refresh_token_by_method, rest_get_usage_limits,
    TokenRefreshResult, UsageResponse,
};
use crate::kiro::auth::{
    profile_arn_candidates, read_kiro_auth_token, resolve_profile_arn, write_kiro_auth_token,
    WriteTokenInput,
};
use crate::kiro::cli_auth::{assert_kiro_cli_db, write_kiro_cli_auth, WriteKiroCliInput};
use crate::kiro::profile::schedule_ide_usage_refresh;
use crate::kiro::profile_arn::{
    may_retry_profile, profile_arn_candidates as resolve_profile_candidates, AccountIdentity,
    ProfileOperation,
};
use crate::logging::log;
use crate::types::{
    is_credential_rejected, Account, AccountSnapshot, KiroCliLoginInput, KiroCliLoginResult,
    RefreshTokenResult, SwitchAccountInput, SwitchAccountResult, VerifyCredentialsInput,
    DEFAULT_REGION,
};
use crate::utils::now_ms;
use rand::Rng;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use tokio::sync::watch;

const DEFAULT_EXPIRES_IN: i64 = 3600;

static LAST_SWITCHED_ACCOUNT_ID: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static REFRESH_IN_FLIGHT: OnceLock<
    Mutex<HashMap<String, watch::Receiver<Option<Result<RefreshTokenResult, String>>>>>,
> = OnceLock::new();

fn last_switched_lock() -> &'static Mutex<Option<String>> {
    LAST_SWITCHED_ACCOUNT_ID.get_or_init(|| Mutex::new(None))
}

fn refresh_in_flight_lock(
) -> &'static Mutex<HashMap<String, watch::Receiver<Option<Result<RefreshTokenResult, String>>>>> {
    REFRESH_IN_FLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone)]
pub struct CheckStatusError {
    pub message: String,
    pub is_banned: bool,
}

impl std::fmt::Display for CheckStatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for CheckStatusError {}

fn expires_at_iso(expires_in: i64) -> String {
    let target = now_ms() + expires_in * 1000;
    chrono::DateTime::from_timestamp_millis(target)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn set_last_switched_account_id(id: Option<&str>) {
    *last_switched_lock().lock().unwrap() = id.map(ToString::to_string);
}

pub fn forget_switched_accounts(ids: &[String]) {
    let set: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let mut g = last_switched_lock().lock().unwrap();
    if let Some(ref cur) = *g {
        if set.contains(cur.as_str()) {
            *g = None;
        }
    }
}

fn resolve_idp(provider: Option<&str>, auth_method: Option<&str>, fallback: Option<&str>) -> String {
    if auth_method == Some("social") {
        provider
            .or(fallback)
            .unwrap_or("Google")
            .to_string()
    } else {
        provider
            .or(fallback)
            .unwrap_or("BuilderId")
            .to_string()
    }
}

fn infer_auth_method(provider: Option<&str>, explicit: Option<&str>) -> String {
    if let Some(ex) = explicit.filter(|s| !s.is_empty()) {
        return ex.to_string();
    }
    if provider == Some("Github") || provider == Some("Google") {
        "social".to_string()
    } else {
        "IdC".to_string()
    }
}

fn is_retryable_error(msg: &str) -> bool {
    if is_auth_scope_error(msg) || is_banned_error(msg) {
        return false;
    }
    let lower = msg.to_lowercase();
    lower.contains("timeout")
        || lower.contains("etimedout")
        || lower.contains("econnreset")
        || lower.contains("econnrefused")
        || lower.contains("enotfound")
        || lower.contains("eai_again")
        || lower.contains("socket")
        || lower.contains("network")
        || lower.contains("fetch failed")
        || lower.contains("aborted")
        || msg.contains("超时")
        || lower.contains("500")
        || lower.contains("502")
        || lower.contains("503")
        || lower.contains("504")
}

struct RefreshCredentials<'a> {
    refresh_token: &'a str,
    client_id: &'a str,
    client_secret: &'a str,
    region: &'a str,
    auth_method: &'a str,
}

fn assert_refresh_credentials(cred: &RefreshCredentials<'_>, oidc_error: &str) -> Result<(), String> {
    if cred.refresh_token.is_empty() {
        return Err("缺少 Refresh Token".to_string());
    }
    if cred.auth_method != "social" && (cred.client_id.is_empty() || cred.client_secret.is_empty()) {
        return Err(oidc_error.to_string());
    }
    Ok(())
}

struct UsageIdentity<'a> {
    profile_arn: Option<&'a str>,
    auth_method: Option<&'a str>,
    region: Option<&'a str>,
}

async fn with_retry<T, F, Fut>(label: &str, mut f: F) -> Result<T, (String, Option<bool>)>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, (String, Option<bool>)>>,
{
    let attempts = 3usize;
    let mut last_err = (String::new(), None);
    for i in 0..attempts {
        match f().await {
            Ok(v) => return Ok(v),
            Err((msg, retryable_opt)) => {
                let retryable = retryable_opt.unwrap_or_else(|| is_retryable_error(&msg));
                last_err = (msg.clone(), retryable_opt);
                if i == attempts - 1 || !retryable {
                    break;
                }
                log(
                    "warn",
                    &format!(
                        "[AccountService] {label} 第 {} 次失败，准备重试：{msg}",
                        i + 1
                    ),
                );
                let jitter: u64 = rand::thread_rng().gen_range(0..300);
                let delay = 600 * (i as u64 + 1) + jitter;
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            }
        }
    }
    Err(last_err)
}

async fn query_usage(
    access_token: &str,
    idp: &str,
    input: &UsageIdentity<'_>,
) -> Result<(UsageResponse, Option<String>), String> {
    if let Some(portal) = with_retry("查询用量", || async {
        get_portal_usage_if_enabled(access_token, idp)
            .await
            .map_err(|e| (e, None))
    })
    .await
    .map_err(|(e, _)| e)?
    {
        // 门户成功不代表验证过企业 ARN，沿用已有值，不生成兜底值
        let profile_arn = if idp == "Enterprise" {
            input.profile_arn.map(ToString::to_string)
        } else {
            Some(resolve_profile_arn(
                input.profile_arn,
                input.auth_method,
                Some(idp),
                input.region,
            ))
        };
        return Ok((portal, profile_arn));
    }

    let identity = AccountIdentity {
        profile_arn: input.profile_arn.map(ToString::to_string),
        region: input.region.map(ToString::to_string),
        idp: Some(idp.to_string()),
        auth_method: input.auth_method.map(ToString::to_string),
    };
    let mut iter = resolve_profile_candidates(access_token, identity, ProfileOperation::Usage);
    let mut last_error = String::from("查询用量失败");

    loop {
        let candidate = match iter.next().await {
            Ok(Some(arn)) => arn,
            Ok(None) => break,
            Err(err) => {
                last_error = err;
                break;
            }
        };
        match with_retry("查询用量", || async {
            rest_get_usage_limits(access_token, Some(&candidate), input.region)
                .await
                .map_err(|e| (e, None))
        })
        .await
        {
            Ok(usage) => return Ok((usage, Some(candidate))),
            Err((msg, _)) => {
                last_error = msg.clone();
                if is_banned_error(&msg) || !may_retry_profile(&msg) {
                    return Err(msg);
                }
            }
        }
    }
    Err(last_error)
}

async fn refresh_with_credentials(cred: &RefreshCredentials<'_>) -> TokenRefreshResult {
    refresh_token_by_method(
        cred.refresh_token,
        cred.client_id,
        cred.client_secret,
        cred.region,
        Some(cred.auth_method),
    )
    .await
}

async fn refresh_with_retry(
    label: &str,
    cred: &RefreshCredentials<'_>,
    fallback_error: &str,
) -> Result<TokenRefreshResult, String> {
    with_retry(label, || async {
        let res = refresh_with_credentials(cred).await;
        if !res.success || res.access_token.as_deref().unwrap_or("").is_empty() {
            let msg = res
                .error
                .unwrap_or_else(|| fallback_error.to_string());
            Err((msg, res.retryable))
        } else {
            Ok(res)
        }
    })
    .await
    .map_err(|(msg, _)| msg)
}

pub async fn verify_credentials(input: VerifyCredentialsInput) -> Result<AccountSnapshot, String> {
    crate::net::direct_renewal::with_cloud_import(verify_credentials_inner(input)).await
}

async fn verify_credentials_inner(input: VerifyCredentialsInput) -> Result<AccountSnapshot, String> {
    let client_id = input.client_id.as_deref().unwrap_or("");
    let client_secret = input.client_secret.as_deref().unwrap_or("");
    let region = input
        .region
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_REGION);
    let provider = input
        .provider
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("BuilderId");
    let auth_method = infer_auth_method(Some(provider), input.auth_method.as_deref());

    let cred = RefreshCredentials {
        refresh_token: &input.refresh_token,
        client_id,
        client_secret,
        region,
        auth_method: &auth_method,
    };
    assert_refresh_credentials(&cred, "IdC 账号需要同时提供 Client ID 与 Client Secret")?;

    let refreshed = refresh_with_credentials(&cred).await;
    let access_token = refreshed
        .access_token
        .as_deref()
        .filter(|_| refreshed.success)
        .ok_or_else(|| {
            format!(
                "Token 刷新失败：{}",
                refreshed.error.as_deref().unwrap_or("未知错误")
            )
        })?
        .to_string();

    let idp = resolve_idp(Some(provider), Some(&auth_method), None);
    let (usage, profile_arn) = query_usage(
        &access_token,
        &idp,
        &UsageIdentity {
            profile_arn: input.profile_arn.as_deref(),
            auth_method: Some(&auth_method),
            region: Some(region),
        },
    )
    .await?;
    let parsed = parse_usage_response(&usage);

    Ok(AccountSnapshot {
        email: parsed.email.unwrap_or_default(),
        user_id: parsed.user_id,
        idp: Some(idp),
        access_token: Some(access_token),
        refresh_token: Some(
            refreshed
                .refresh_token
                .filter(|s| !s.is_empty())
                .unwrap_or(input.refresh_token),
        ),
        expires_in: Some(refreshed.expires_in.unwrap_or(DEFAULT_EXPIRES_IN)),
        profile_arn,
        subscription: parsed.subscription,
        usage: parsed.usage,
    })
}

pub async fn check_account_status(account: &Account) -> Result<AccountSnapshot, CheckStatusError> {
    let access_token = account.credentials.access_token.as_str();
    let refresh_token = account.credentials.refresh_token.as_str();
    let client_id = account.credentials.client_id.as_deref().unwrap_or("");
    let client_secret = account.credentials.client_secret.as_deref().unwrap_or("");
    let region = account.credentials.region.as_deref().unwrap_or(DEFAULT_REGION);
    let auth_method = account.credentials.auth_method.as_deref();
    let provider = account.credentials.provider.as_deref();
    let idp = resolve_idp(provider, auth_method, Some(account.idp.as_str()));

    if access_token.is_empty() && refresh_token.is_empty() {
        return Err(CheckStatusError {
            message: "账号缺少凭证".to_string(),
            is_banned: false,
        });
    }

    let query = |token: String| {
        let idp = idp.clone();
        let profile_arn = account
            .profile_arn
            .clone()
            .or_else(|| account.credentials.profile_arn.clone());
        let auth_method_owned = auth_method.map(ToString::to_string);
        let region_owned = region.to_string();
        let fallback_email = account.email.clone();

        async move {
            let (usage, resolved_arn) = query_usage(
                &token,
                &idp,
                &UsageIdentity {
                    profile_arn: profile_arn.as_deref(),
                    auth_method: auth_method_owned.as_deref(),
                    region: Some(&region_owned),
                },
            )
            .await?;

            let parsed = parse_usage_response(&usage);
            let user_info = if parsed.email.is_some() && parsed.user_id.is_some() {
                None
            } else {
                match get_user_info(&token, &idp).await {
                    Ok(ui) => Some(ui),
                    Err(err_msg) => {
                        if is_banned_error(&err_msg) {
                            return Err(err_msg);
                        }
                        None
                    }
                }
            };

            Ok(AccountSnapshot {
                email: parsed
                    .email
                    .or_else(|| user_info.as_ref().and_then(|u| u.email.clone()))
                    .unwrap_or(fallback_email),
                user_id: parsed
                    .user_id
                    .or_else(|| user_info.as_ref().and_then(|u| u.user_id.clone())),
                idp: Some(
                    user_info
                        .and_then(|u| u.idp)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(idp),
                ),
                access_token: None,
                refresh_token: None,
                expires_in: None,
                profile_arn: resolved_arn,
                subscription: parsed.subscription,
                usage: parsed.usage,
            })
        }
    };

    let first_err = if access_token.is_empty() {
        "HTTP 401: missing access token".to_string()
    } else {
        match query(access_token.to_string()).await {
            Ok(snap) => return Ok(snap),
            Err(e) => e,
        }
    };

    if is_banned_error(&first_err) {
        return Err(CheckStatusError {
            message: first_err,
            is_banned: true,
        });
    }

    let can_refresh = !refresh_token.is_empty()
        && (auth_method == Some("social") || (!client_id.is_empty() && !client_secret.is_empty()));
    if !first_err.contains("401") || !can_refresh {
        return Err(CheckStatusError {
            message: first_err,
            is_banned: false,
        });
    }

    let cred = RefreshCredentials {
        refresh_token,
        client_id,
        client_secret,
        region,
        auth_method: auth_method.unwrap_or("IdC"),
    };
    let refreshed = refresh_with_credentials(&cred).await;
    let new_access = match refreshed.access_token.filter(|_| refreshed.success) {
        Some(t) if !t.is_empty() => t,
        _ => {
            return Err(CheckStatusError {
                message: format!(
                    "Token 过期且刷新失败：{}",
                    refreshed.error.as_deref().unwrap_or("未知错误")
                ),
                is_banned: false,
            });
        }
    };

    match query(new_access.clone()).await {
        Ok(mut snap) => {
            snap.access_token = Some(new_access);
            snap.refresh_token = refreshed.refresh_token;
            snap.expires_in = Some(refreshed.expires_in.unwrap_or(DEFAULT_EXPIRES_IN));
            Ok(snap)
        }
        Err(e) => {
            let is_banned = is_banned_error(&e);
            Err(CheckStatusError {
                message: e,
                is_banned,
            })
        }
    }
}

#[derive(Debug, Clone)]
pub struct SyncIdeResult {
    pub synced_to_ide: bool,
    pub sync_skip_reason: Option<String>,
}

pub async fn sync_credentials_to_ide(
    account: &Account,
    access_token: &str,
    refresh_token: &str,
    expires_in: i64,
    previous_refresh_token: &str,
) -> SyncIdeResult {
    let disk = read_kiro_auth_token().await;
    let match_by_refresh = disk
        .as_ref()
        .map(|d| d.refresh_token == previous_refresh_token || d.refresh_token == refresh_token)
        .unwrap_or(false);
    let match_by_switch = last_switched_lock()
        .lock()
        .unwrap()
        .as_deref()
        == Some(account.id.as_str());

    if !match_by_refresh && !match_by_switch {
        return SyncIdeResult {
            synced_to_ide: false,
            sync_skip_reason: Some(if disk.is_some() {
                "该账号不是 Kiro IDE 当前激活账号，已跳过磁盘同步".to_string()
            } else {
                "本地未找到 kiro-auth-token.json（IDE 未登录），已跳过磁盘同步".to_string()
            }),
        };
    }

    let auth_method = account.credentials.auth_method.as_deref();
    let provider = account
        .credentials
        .provider
        .clone()
        .or_else(|| disk.as_ref().and_then(|d| d.provider.clone()))
        .or_else(|| {
            if account.idp.is_empty() {
                None
            } else {
                Some(account.idp.clone())
            }
        })
        .unwrap_or_else(|| "BuilderId".to_string());
    let region = account
        .credentials
        .region
        .clone()
        .or_else(|| disk.as_ref().and_then(|d| d.region.clone()));

    let profile_arn = account
        .profile_arn
        .clone()
        .or_else(|| account.credentials.profile_arn.clone())
        .or_else(|| disk.as_ref().and_then(|d| d.profile_arn.clone()))
        .or_else(|| {
            if auth_method == Some("social") {
                Some(resolve_profile_arn(
                    None,
                    auth_method,
                    Some(&provider),
                    region.as_deref(),
                ))
            } else {
                None
            }
        });

    let write_res = write_kiro_auth_token(WriteTokenInput {
        access_token: access_token.to_string(),
        refresh_token: refresh_token.to_string(),
        expires_at_iso: expires_at_iso(expires_in),
        auth_method: if auth_method == Some("social") {
            "social".to_string()
        } else {
            "IdC".to_string()
        },
        provider,
        region,
        start_url: account.credentials.start_url.clone(),
        client_id: account.credentials.client_id.clone(),
        client_secret: account.credentials.client_secret.clone(),
        profile_arn,
        prune_stale_registrations: false,
    })
    .await;

    match write_res {
        Ok(_) => {
            *last_switched_lock().lock().unwrap() = Some(account.id.clone());
            SyncIdeResult {
                synced_to_ide: true,
                sync_skip_reason: None,
            }
        }
        Err(e) => SyncIdeResult {
            synced_to_ide: false,
            sync_skip_reason: Some(format!("磁盘同步失败：{e}")),
        },
    }
}

async fn disk_refresh_token_for(account: &Account, used_token: &str) -> Option<String> {
    let owns_ide = last_switched_lock()
        .lock()
        .unwrap()
        .as_deref()
        == Some(account.id.as_str())
        || account.is_active;
    if !owns_ide {
        return None;
    }

    let disk = read_kiro_auth_token().await?;
    let disk_token = disk.refresh_token;
    if disk_token.is_empty() || disk_token == used_token {
        return None;
    }

    let disk_is_social = disk.auth_method.as_deref() == Some("social");
    let acc_is_social = account.credentials.auth_method.as_deref() == Some("social");
    if disk_is_social != acc_is_social {
        return None;
    }

    let account_provider = account
        .credentials
        .provider
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(account.idp.as_str());
    if let Some(ref dp) = disk.provider {
        if !account_provider.is_empty() && dp != account_provider {
            return None;
        }
    }
    Some(disk_token)
}

async fn perform_refresh_account_token(account: &Account) -> Result<RefreshTokenResult, String> {
    let refresh_token = account.credentials.refresh_token.as_str();
    let client_id = account.credentials.client_id.as_deref().unwrap_or("");
    let client_secret = account.credentials.client_secret.as_deref().unwrap_or("");
    let region = account.credentials.region.as_deref().unwrap_or(DEFAULT_REGION);
    let auth_method = account.credentials.auth_method.as_deref().unwrap_or("IdC");

    let cred = RefreshCredentials {
        refresh_token,
        client_id,
        client_secret,
        region,
        auth_method,
    };
    assert_refresh_credentials(&cred, "缺少 OIDC 刷新凭证（clientId / clientSecret）")?;

    let mut used_refresh_token = refresh_token.to_string();
    let result = match refresh_with_retry("刷新 Token", &cred, "Token 刷新失败").await {
        Ok(r) => r,
        Err(msg) => {
            let fallback = if is_credential_rejected(&msg) {
                disk_refresh_token_for(account, refresh_token).await
            } else {
                None
            };
            let Some(fb) = fallback else {
                return Err(msg);
            };
            log(
                "warn",
                "[AccountService] 内存中的 refreshToken 已作废，改用 Kiro IDE 磁盘上的最新凭证重试",
            );
            used_refresh_token = fb.clone();
            let fb_cred = RefreshCredentials {
                refresh_token: &fb,
                client_id,
                client_secret,
                region,
                auth_method,
            };
            refresh_with_retry("用磁盘凭证刷新 Token", &fb_cred, "Token 刷新失败").await?
        }
    };

    let access_token = result.access_token.unwrap_or_default();
    let new_refresh_token = result
        .refresh_token
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| used_refresh_token.clone());
    let expires_in = result.expires_in.unwrap_or(DEFAULT_EXPIRES_IN);

    let sync_res = sync_credentials_to_ide(
        account,
        &access_token,
        &new_refresh_token,
        expires_in,
        &used_refresh_token,
    )
    .await;

    Ok(RefreshTokenResult {
        access_token,
        refresh_token: new_refresh_token,
        expires_in,
        synced_to_ide: sync_res.synced_to_ide,
        sync_skip_reason: sync_res.sync_skip_reason,
    })
}

struct InFlightGuard(String);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        refresh_in_flight_lock().lock().unwrap().remove(&self.0);
    }
}

pub async fn refresh_account_token(account: &Account) -> Result<RefreshTokenResult, String> {
    let role = {
        let mut map = refresh_in_flight_lock().lock().unwrap();
        if let Some(rx) = map.get(&account.id) {
            Err(rx.clone())
        } else {
            let (tx, rx) = watch::channel(None);
            map.insert(account.id.clone(), rx);
            Ok(tx)
        }
    };

    match role {
        Ok(tx) => {
            let _guard = InFlightGuard(account.id.clone());
            let res = perform_refresh_account_token(account).await;
            let _ = tx.send(Some(res.clone()));
            res
        }
        Err(mut rx) => loop {
            if let Some(ref val) = *rx.borrow() {
                return val.clone();
            }
            if rx.changed().await.is_err() {
                return Err("刷新任务被意外中断".to_string());
            }
        },
    }
}

pub async fn switch_account(input: SwitchAccountInput) -> Result<SwitchAccountResult, CheckStatusError> {
    let client_id = input.client_id.as_deref().unwrap_or("");
    let client_secret = input.client_secret.as_deref().unwrap_or("");
    let region = input
        .region
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_REGION);
    let provider = input
        .provider
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("BuilderId");
    let auth_method = infer_auth_method(Some(provider), input.auth_method.as_deref());
    let idp = resolve_idp(Some(provider), Some(&auth_method), None);
    let mut notes = Vec::new();

    let mut access_token = input.access_token.clone();
    let mut final_refresh_token = input.refresh_token.clone();
    let mut expires_in = DEFAULT_EXPIRES_IN;

    if !input.refresh_token.is_empty() {
        let cred = RefreshCredentials {
            refresh_token: &input.refresh_token,
            client_id,
            client_secret,
            region,
            auth_method: &auth_method,
        };
        match refresh_with_retry("切号前刷新 Token", &cred, "未知错误").await {
            Ok(refreshed) => {
                access_token = refreshed.access_token.unwrap_or_default();
                final_refresh_token = refreshed
                    .refresh_token
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| input.refresh_token.clone());
                expires_in = refreshed.expires_in.unwrap_or(DEFAULT_EXPIRES_IN);
            }
            Err(err_msg) => {
                return Err(CheckStatusError {
                    message: format!(
                        "刷新 Token 失败，已中止切换以避免 Kiro IDE 被强制登出。原因：{err_msg}"
                    ),
                    is_banned: false,
                });
            }
        }
    }

    let mut known_arn = input.profile_arn.clone();
    if provider == "Enterprise" && known_arn.as_deref().unwrap_or("").is_empty() {
        let profiles = list_available_profiles(&access_token, Some(region)).await;
        if let Some(first_arn) = profiles.into_iter().next() {
            notes.push(format!("已获取企业账号的真实 profileArn：{first_arn}"));
            known_arn = Some(first_arn);
        }
    }

    let candidates = profile_arn_candidates(
        known_arn.as_deref(),
        Some(&auth_method),
        Some(provider),
        Some(region),
    );
    let mut chosen: Option<Option<String>> = None;
    let mut verify_error: Option<String> = None;

    for candidate in candidates {
        match with_retry("校验 profileArn", || async {
            crate::kiro::api::get_usage_and_limits(
                &access_token,
                &idp,
                candidate.as_deref(),
                Some(region),
            )
            .await
            .map_err(|e| (e, None))
        })
        .await
        {
            Ok(_) => {
                chosen = Some(candidate);
                verify_error = None;
                break;
            }
            Err((msg, _)) => {
                let display_msg = if msg.is_empty() {
                    "用量接口没有返回可识别的结果".to_string()
                } else {
                    msg.clone()
                };
                verify_error = Some(display_msg.clone());
                if is_banned_error(&msg) {
                    return Err(CheckStatusError {
                        message: msg,
                        is_banned: true,
                    });
                }
                if !is_auth_scope_error(&msg) {
                    break;
                }
                notes.push(format!(
                    "profileArn {} 校验失败，换下一个候选",
                    candidate.as_deref().unwrap_or("(不写)")
                ));
            }
        }
    }

    let verified = chosen.is_some();
    let arn_to_write = if let Some(c) = chosen {
        c
    } else {
        let fallback = resolve_profile_arn(
            known_arn.as_deref(),
            Some(&auth_method),
            Some(provider),
            Some(region),
        );
        notes.push(format!("未能实测通过，按默认规则写入 profileArn：{fallback}"));
        Some(fallback)
    };

    let write_res = write_kiro_auth_token(WriteTokenInput {
        access_token: access_token.clone(),
        refresh_token: final_refresh_token.clone(),
        expires_at_iso: expires_at_iso(expires_in),
        auth_method,
        provider: provider.to_string(),
        region: Some(region.to_string()),
        start_url: input.start_url,
        client_id: input.client_id,
        client_secret: input.client_secret,
        profile_arn: arn_to_write.clone(),
        prune_stale_registrations: true,
    })
    .await
    .map_err(|message| CheckStatusError {
        message,
        is_banned: false,
    })?;

    if write_res.pruned_registrations > 0 {
        notes.push(format!(
            "清理了 {} 个陈旧的客户端注册文件",
            write_res.pruned_registrations
        ));
    }

    *last_switched_lock().lock().unwrap() = Some(input.account_id);
    schedule_ide_usage_refresh(arn_to_write.clone(), provider.to_string());

    Ok(SwitchAccountResult {
        access_token,
        refresh_token: final_refresh_token,
        expires_in,
        token_path: write_res.token_path,
        client_reg_path: write_res.client_reg_path,
        profile_arn: arn_to_write,
        verified,
        verify_error: if verified {
            None
        } else {
            Some(verify_error.unwrap_or_else(|| "用量接口没有返回可识别的结果".to_string()))
        },
        notes: Some(notes),
    })
}

pub async fn login_account_to_cli(input: KiroCliLoginInput) -> Result<KiroCliLoginResult, String> {
    assert_kiro_cli_db()?;

    let client_id = input.client_id.as_deref().unwrap_or("");
    let client_secret = input.client_secret.as_deref().unwrap_or("");
    let region = input
        .region
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_REGION);
    let provider = input
        .provider
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("BuilderId");
    let auth_method = infer_auth_method(Some(provider), input.auth_method.as_deref());

    if auth_method != "social" && (client_id.is_empty() || client_secret.is_empty()) {
        return Err("IdC / BuilderId 账号需要 clientId 与 clientSecret 才能写入 kiro-cli".to_string());
    }

    let mut access_token = input.access_token.clone();
    let mut final_refresh_token = input.refresh_token.clone();
    let mut expires_in = DEFAULT_EXPIRES_IN;

    if !input.refresh_token.is_empty() {
        let cred = RefreshCredentials {
            refresh_token: &input.refresh_token,
            client_id,
            client_secret,
            region,
            auth_method: &auth_method,
        };
        let refreshed = refresh_with_retry("写入 kiro-cli 前刷新 Token", &cred, "未知错误")
            .await
            .map_err(|e| format!("刷新 Token 失败，已中止写入以避免 kiro-cli 存入作废凭证。原因：{e}"))?;
        access_token = refreshed.access_token.unwrap_or_default();
        final_refresh_token = refreshed
            .refresh_token
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| input.refresh_token.clone());
        expires_in = refreshed.expires_in.unwrap_or(DEFAULT_EXPIRES_IN);
    }

    let arn_to_write = if auth_method == "social" {
        Some(
            input
                .profile_arn
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    resolve_profile_arn(None, Some(&auth_method), Some(provider), Some(region))
                }),
        )
    } else {
        None
    };

    let result = write_kiro_cli_auth(WriteKiroCliInput {
        access_token: access_token.clone(),
        refresh_token: final_refresh_token.clone(),
        expires_at_iso: expires_at_iso(expires_in),
        auth_method,
        provider: provider.to_string(),
        region: Some(region.to_string()),
        start_url: input.start_url,
        client_id: input.client_id,
        client_secret: input.client_secret,
        profile_arn: arn_to_write,
    })
    .await?;

    Ok(KiroCliLoginResult {
        db_path: result.db_path,
        backup_path: result.backup_path,
        keychain_written: result.keychain_written,
        verified: result.verified,
        account_type: result.account_type,
        verify_error: result.verify_error,
        notes: result.notes,
        access_token,
        refresh_token: final_refresh_token,
        expires_in,
    })
}
