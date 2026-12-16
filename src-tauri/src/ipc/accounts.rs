use crate::accounts::online_login::{
    cancel_login, complete_social_login, poll_builder_id_login, poll_enterprise_login,
    start_builder_id_login, start_enterprise_login, start_social_login,
};
use crate::accounts::proactive_renewal::{
    clear_proactive_renewal, schedule_for_active_account, schedule_proactive_renewal,
};
use crate::accounts::refresh_log::{
    abort_stale_refresh_task_logs, clear_refresh_task_logs, get_refresh_task_logs,
    upsert_refresh_task_log,
};
use crate::accounts::usage_history::{
    append_usage_point, clear_usage_history, get_recent_usage, get_usage_history,
    prune_usage_history, RecentUsage,
};
use crate::accounts::{
    check_account_status, forget_switched_accounts, login_account_to_cli, refresh_account_token,
    set_last_switched_account_id, switch_account, sync_credentials_to_ide, verify_credentials,
};
use crate::desktop::portal::{open_account_portal, open_in_app_url};
use crate::kiro::api_key::{create_account_api_key, delete_account_api_key, list_account_api_keys};
use crate::kiro::auth::{
    clear_kiro_sso_cache, read_kiro_auth_token, read_local_kiro_credentials, sso_cache_file,
};
use crate::kiro::chat::{list_kiro_models, stream_kiro_chat};
use crate::kiro::cli_auth::{kiro_cli_revealable_path, logout_kiro_cli, read_kiro_cli_active};
use crate::kiro::process::restart_kiro_ide;
use crate::kiro::subscription::{
    create_subscription_checkout, get_subscription_entry, list_subscription_plans,
};
use crate::kiro::tools_install::detect_kiro_tools;
use crate::store::{delete_account_data, set_account_data, view_account_data};
use crate::types::{
    ok_empty, Account, AccountApiKeyList, AccountSnapshot, AccountStoreData, AccountUsage,
    ChatTestChunk, ChatTestInput, ChatTestResponse, ChatTestResult, CheckStatusResponse,
    CreateApiKeyResult, DeleteApiKeyResult, IpcEmpty, IpcResult, KiroActiveToken, KiroCliActive,
    KiroCliLoginInput, KiroCliLoginResult, KiroModelInfo, KiroToolsInstallInfo,
    LocalKiroCredentials, LoginPollResult, OnlineLoginCredentials, RefreshTaskLog,
    RefreshTokenResult, RestartIdeResult, SubscriptionEntry, SubscriptionPlan, SwitchAccountInput,
    SwitchAccountResult, UsageHistoryEntry, VerifyCredentialsInput, BuilderIdStartInfo,
    DEFAULT_REGION,
};
use crate::utils::now_ms;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, Emitter};
use tauri_plugin_opener::OpenerExt;
use tokio_util::sync::CancellationToken;

static ACCOUNT_CHAT_ABORTERS: OnceLock<Mutex<HashMap<String, CancellationToken>>> = OnceLock::new();

fn account_chat_aborters() -> &'static Mutex<HashMap<String, CancellationToken>> {
    ACCOUNT_CHAT_ABORTERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn reschedule_if_synced(account_id: &str, refreshed: Option<&RefreshTokenResult>) {
    if let Some(r) = refreshed {
        if r.synced_to_ide {
            schedule_proactive_renewal(account_id, now_ms() + r.expires_in * 1000);
        }
    }
}

pub(crate) fn reveal_or_open_dir(app: &AppHandle, file: &Path) {
    if file.exists() {
        let _ = app.opener().reveal_item_in_dir(file);
    } else if let Some(parent) = file.parent() {
        let _ = app.opener().open_path(parent.to_string_lossy(), None::<&str>);
    }
}

#[tauri::command]
pub fn accounts_load() -> IpcResult<AccountStoreData> {
    IpcResult::ok(view_account_data())
}

#[tauri::command]
pub fn accounts_save(data: AccountStoreData) -> IpcEmpty {
    let keep_ids: Vec<String> = data.accounts.iter().map(|a| a.id.clone()).collect();
    set_account_data(data);
    prune_usage_history(&keep_ids);
    ok_empty()
}

#[tauri::command]
pub fn accounts_delete(ids: Vec<String>) -> IpcResult<Value> {
    let (accounts, removed) = delete_account_data(&ids);
    if removed > 0 {
        let keep_ids: Vec<String> = accounts.accounts.iter().map(|a| a.id.clone()).collect();
        prune_usage_history(&keep_ids);
        forget_switched_accounts(&ids);
        schedule_for_active_account();
    }
    IpcResult::ok(json!({ "accounts": accounts, "removed": removed }))
}

#[tauri::command]
pub fn usage_history(account_id: String) -> IpcResult<Vec<UsageHistoryEntry>> {
    IpcResult::ok(get_usage_history(&account_id))
}

#[tauri::command]
pub fn usage_recent(subject_ids: Vec<String>) -> IpcResult<HashMap<String, RecentUsage>> {
    IpcResult::ok(get_recent_usage(&subject_ids, None))
}

#[tauri::command]
pub fn usage_record(account_id: String, usage: AccountUsage) -> IpcResult<Value> {
    let recorded = append_usage_point(&account_id, &usage);
    IpcResult::ok(json!({ "recorded": recorded }))
}

#[tauri::command]
pub fn usage_clear_history(account_id: String) -> IpcResult<Value> {
    let cleared = clear_usage_history(&account_id);
    IpcResult::ok(json!({ "cleared": cleared }))
}

#[tauri::command]
pub fn refresh_log_list() -> IpcResult<Vec<RefreshTaskLog>> {
    IpcResult::ok(get_refresh_task_logs())
}

#[tauri::command]
pub fn refresh_log_abort_stale(keep_ids: Vec<String>) -> IpcResult<Vec<RefreshTaskLog>> {
    IpcResult::ok(abort_stale_refresh_task_logs(&keep_ids))
}

#[tauri::command]
pub fn refresh_log_upsert(entry: RefreshTaskLog) -> IpcEmpty {
    upsert_refresh_task_log(entry);
    ok_empty()
}

#[tauri::command]
pub fn refresh_log_clear(scope: Option<String>) -> IpcResult<Value> {
    let valid_scope = match scope.as_deref() {
        Some("account") => Some("account"),
        Some("apikey") => Some("apikey"),
        _ => None,
    };
    let cleared = clear_refresh_task_logs(valid_scope);
    IpcResult::ok(json!({ "cleared": cleared }))
}

#[tauri::command]
pub async fn accounts_verify(input: VerifyCredentialsInput) -> IpcResult<AccountSnapshot> {
    match verify_credentials(input).await {
        Ok(snap) => IpcResult::ok(snap),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn accounts_refresh_token(account: Account) -> IpcResult<RefreshTokenResult> {
    match refresh_account_token(&account).await {
        Ok(res) => {
            reschedule_if_synced(&account.id, Some(&res));
            IpcResult::ok(res)
        }
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn accounts_create_api_key(
    account: Account,
    label: String,
) -> IpcResult<CreateApiKeyResult> {
    match create_account_api_key(&account, &label).await {
        Ok(res) => {
            reschedule_if_synced(&account.id, res.refreshed.as_ref());
            IpcResult::ok(res)
        }
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn accounts_list_api_keys(account: Account) -> IpcResult<AccountApiKeyList> {
    match list_account_api_keys(&account).await {
        Ok(res) => {
            reschedule_if_synced(&account.id, res.refreshed.as_ref());
            IpcResult::ok(res)
        }
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn accounts_delete_api_key(
    account: Account,
    key_id: String,
) -> IpcResult<DeleteApiKeyResult> {
    match delete_account_api_key(&account, &key_id).await {
        Ok(res) => {
            reschedule_if_synced(&account.id, res.refreshed.as_ref());
            IpcResult::ok(res)
        }
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn accounts_open_portal(app: AppHandle, account: Account) -> IpcResult<Value> {
    match open_account_portal(&app, account).await {
        Ok(val) => IpcResult::ok(val),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn accounts_subscription_entry(account: Account) -> IpcResult<SubscriptionEntry> {
    match get_subscription_entry(&account).await {
        Ok(entry) => IpcResult::ok(entry),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn accounts_subscription_checkout(
    account: Account,
    subscription_type: String,
    reject_subscribed: Option<bool>,
) -> IpcResult<Value> {
    match create_subscription_checkout(
        &account,
        &subscription_type,
        reject_subscribed.unwrap_or(false),
    )
    .await
    {
        Ok(res) => IpcResult::ok(json!({ "url": res.url })),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn accounts_subscription_plans(account: Account) -> IpcResult<Vec<SubscriptionPlan>> {
    match list_subscription_plans(&account).await {
        Ok(plans) => IpcResult::ok(plans),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn app_open_in_app_browser(
    app: AppHandle,
    url: String,
    title: Option<String>,
) -> IpcResult<Value> {
    match open_in_app_url(&app, &url, title.as_deref()).await {
        Ok(val) => IpcResult::ok(val),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn accounts_check_status(account: Account) -> CheckStatusResponse {
    match check_account_status(&account).await {
        Ok(snapshot) => {
            if let (Some(at), Some(rt)) = (
                snapshot.access_token.as_ref(),
                snapshot.refresh_token.as_ref(),
            ) {
                if !at.is_empty() && !rt.is_empty() && rt != &account.credentials.refresh_token {
                    let expires_in = snapshot.expires_in.unwrap_or(3600);
                    let synced = sync_credentials_to_ide(
                        &account,
                        at,
                        rt,
                        expires_in,
                        &account.credentials.refresh_token,
                    )
                    .await;
                    if synced.synced_to_ide {
                        schedule_proactive_renewal(&account.id, now_ms() + expires_in * 1000);
                    }
                }
            }
            CheckStatusResponse {
                success: true,
                data: Some(snapshot),
                error: None,
                banned: None,
            }
        }
        Err(err) => CheckStatusResponse {
            success: false,
            data: None,
            error: Some(err.message),
            banned: Some(err.is_banned),
        },
    }
}

#[tauri::command]
pub async fn kiro_read_local_credentials() -> IpcResult<LocalKiroCredentials> {
    match read_local_kiro_credentials().await {
        Ok(creds) => IpcResult::ok(creds),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn kiro_get_active_token() -> IpcResult<KiroActiveToken> {
    let Some(token) = read_kiro_auth_token().await else {
        return IpcResult::err("本地没有 Kiro 登录状态");
    };
    IpcResult::ok(KiroActiveToken {
        refresh_token: token.refresh_token,
        access_token: token.access_token,
        expires_at: token.expires_at,
        auth_method: token.auth_method,
        provider: token.provider,
    })
}

#[tauri::command]
pub async fn kiro_switch(input: SwitchAccountInput) -> IpcResult<SwitchAccountResult> {
    let account_id = input.account_id.clone();
    match switch_account(input).await {
        Ok(result) => {
            schedule_proactive_renewal(&account_id, now_ms() + result.expires_in * 1000);
            IpcResult::ok(result)
        }
        Err(e) => IpcResult::err(e.message),
    }
}

#[tauri::command]
pub async fn kiro_logout() -> IpcResult<Value> {
    set_last_switched_account_id(None);
    clear_proactive_renewal(Some("logout ide"));
    let deleted = clear_kiro_sso_cache().await;
    IpcResult::ok(json!({ "deleted": deleted }))
}

#[tauri::command]
pub async fn kiro_restart_ide() -> IpcResult<RestartIdeResult> {
    IpcResult::ok(restart_kiro_ide().await)
}

#[tauri::command]
pub async fn kiro_cli_active() -> IpcResult<Option<KiroCliActive>> {
    IpcResult::ok(read_kiro_cli_active().await)
}

#[tauri::command]
pub async fn kiro_tools_install(fresh: Option<bool>) -> IpcResult<KiroToolsInstallInfo> {
    IpcResult::ok(detect_kiro_tools(fresh.unwrap_or(false)).await)
}

#[tauri::command]
pub async fn kiro_cli_login(input: KiroCliLoginInput) -> IpcResult<KiroCliLoginResult> {
    match login_account_to_cli(input).await {
        Ok(res) => IpcResult::ok(res),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn kiro_cli_reveal(app: AppHandle, target: String) -> IpcEmpty {
    let Some(file) = kiro_cli_revealable_path(&target) else {
        return IpcResult::err("只能定位 kiro-cli 数据目录下的文件");
    };
    reveal_or_open_dir(&app, Path::new(&file));
    ok_empty()
}

#[tauri::command]
pub async fn kiro_cli_logout() -> IpcResult<Value> {
    match logout_kiro_cli().await {
        Ok(res) => IpcResult::ok(json!({
            "cleared": res.cleared,
            "keychainCleared": res.keychain_cleared
        })),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn kiro_list_models(input: Value) -> IpcResult<Vec<KiroModelInfo>> {
    let access_token = input
        .get("accessToken")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let profile_arn = input.get("profileArn").and_then(|v| v.as_str()).map(|s| s.to_string());
    let region = input.get("region").and_then(|v| v.as_str()).map(|s| s.to_string());
    let idp = input.get("idp").and_then(|v| v.as_str()).map(|s| s.to_string());
    let auth_method = input.get("authMethod").and_then(|v| v.as_str()).map(|s| s.to_string());

    match list_kiro_models(
        &access_token,
        profile_arn.as_deref(),
        region.as_deref(),
        idp.as_deref(),
        auth_method.as_deref(),
    )
    .await
    {
        Ok(models) => IpcResult::ok(models),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn kiro_chat_test(
    app: AppHandle,
    request_id: String,
    input: ChatTestInput,
) -> ChatTestResponse {
    let token = CancellationToken::new();
    {
        let mut map = account_chat_aborters().lock().unwrap();
        map.insert(request_id.clone(), token.clone());
    }

    let req_id_chunk = request_id.clone();
    let app_chunk = app.clone();
    let res = stream_kiro_chat(
        &input,
        move |delta| {
            let _ = app_chunk.emit(
                "kiro:chat-chunk",
                ChatTestChunk {
                    request_id: req_id_chunk.clone(),
                    delta: delta.to_string(),
                },
            );
        },
        token.clone(),
    )
    .await;

    {
        let mut map = account_chat_aborters().lock().unwrap();
        if map
            .get(&request_id)
            .map(|existing| existing.is_cancelled() == token.is_cancelled())
            .unwrap_or(false)
        {
            map.remove(&request_id);
        }
    }

    match res {
        Ok(r) => ChatTestResponse {
            success: true,
            data: Some(ChatTestResult {
                endpoint: r.endpoint,
                text: r.text,
                raw: r.raw,
                first_byte_ms: r.first_byte_ms,
                total_ms: r.total_ms,
                model_id: r.model_id,
                thinking_chars: r.thinking_chars,
            }),
            error: None,
            raw: None,
        },
        Err(err) => ChatTestResponse {
            success: false,
            data: None,
            error: Some(err.message),
            raw: Some(err.trace),
        },
    }
}

#[tauri::command]
pub fn kiro_chat_cancel(request_id: String) -> IpcEmpty {
    if let Some(tok) = account_chat_aborters().lock().unwrap().get(&request_id) {
        tok.cancel();
    }
    ok_empty()
}

#[tauri::command]
pub async fn login_start_builder_id(
    app: AppHandle,
    region: Option<String>,
    private_mode: Option<bool>,
) -> IpcResult<BuilderIdStartInfo> {
    let reg = region
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_REGION);
    match start_builder_id_login(&app, Some(reg), private_mode).await {
        Ok(info) => IpcResult::ok(info),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn login_poll_builder_id() -> IpcResult<LoginPollResult> {
    match poll_builder_id_login().await {
        Ok(res) => IpcResult::ok(res),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn login_start_social(
    app: AppHandle,
    provider: String,
    private_mode: Option<bool>,
) -> IpcResult<Value> {
    match start_social_login(&app, &provider, private_mode).await {
        Ok(info) => IpcResult::ok(serde_json::to_value(info).unwrap_or(Value::Null)),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn login_complete_social(
    code: String,
    state: String,
) -> IpcResult<OnlineLoginCredentials> {
    match complete_social_login(&code, &state).await {
        Ok(creds) => IpcResult::ok(creds),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn login_start_enterprise(
    app: AppHandle,
    start_url: String,
    region: Option<String>,
    private_mode: Option<bool>,
) -> IpcResult<Value> {
    let reg = region
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_REGION);
    match start_enterprise_login(&app, &start_url, Some(reg), private_mode).await {
        Ok(info) => IpcResult::ok(serde_json::to_value(info).unwrap_or(Value::Null)),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub async fn login_poll_enterprise() -> IpcResult<LoginPollResult> {
    match poll_enterprise_login().await {
        Ok(res) => IpcResult::ok(res),
        Err(e) => IpcResult::err(e),
    }
}

#[tauri::command]
pub fn login_cancel() -> IpcEmpty {
    cancel_login();
    ok_empty()
}

#[tauri::command]
pub fn accounts_reveal_sso_file(app: AppHandle, target: String) -> IpcEmpty {
    let Some(file) = sso_cache_file(&target) else {
        return IpcResult::err("只能定位 Kiro SSO 缓存目录下的凭证文件");
    };
    reveal_or_open_dir(&app, &file);
    ok_empty()
}
