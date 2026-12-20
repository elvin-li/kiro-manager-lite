use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::LazyLock;

pub const DEFAULT_REGION: &str = "us-east-1";
pub const DEFAULT_PRIMARY_COLOR: &str = "#7c3aed";
pub const DEFAULT_PORTAL_LOCALE: &str = "zh-CN";
pub const DEFAULT_KIRO_IDE_VERSION: &str = "1.4.0";
pub const DEFAULT_AWS_SDK_VERSION: &str = "1.0.44";
pub const LEGACY_DEFAULT_KIRO_IDE_VERSION: &str = "0.12.333";
pub const LEGACY_DEFAULT_AWS_SDK_VERSION: &str = "1.0.39";
pub const PROXY_DEFAULT_KEY_ID: &str = "default";
pub const REFRESH_TASK_LOG_LIMIT: usize = 30;
pub const BACKUP_KEEP_MIN: usize = 1;
pub const BACKUP_KEEP_MAX: usize = 500;
pub const DEFAULT_BACKUP_KEEP: usize = 3;
pub const BACKUP_MIN_INTERVAL_MINUTES: i64 = 5;

pub const FALLBACK_MODEL_IDS: &[&str] = &[
    "auto",
    "claude-sonnet-4.5",
    "claude-sonnet-4",
    "claude-haiku-4.5",
    "claude-opus-4.5",
];

// ============ IPC 统一返回结构 ============

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcResult<T> {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl<T> IpcResult<T> {
    pub fn ok(data: T) -> Self {
        Self {
            success: true,
            data: Some(data),
            error: None,
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            success: false,
            data: None,
            error: Some(msg.into()),
        }
    }
}

pub type IpcEmpty = IpcResult<()>;

pub fn ok_empty() -> IpcEmpty {
    IpcResult {
        success: true,
        data: None,
        error: None,
    }
}

pub fn err_empty(msg: impl Into<String>) -> IpcEmpty {
    IpcResult {
        success: false,
        data: None,
        error: Some(msg.into()),
    }
}

// ============ 账号、订阅与用量 ============

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AccountCredentials {
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_url: Option<String>,
    #[serde(default)]
    pub expires_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_arn: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BonusUsage {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bonus_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub current: f64,
    #[serde(default)]
    pub limit: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ResourceDetail {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name_plural: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overage_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overage_cap: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overage_enabled: Option<bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AccountUsage {
    #[serde(default)]
    pub current: f64,
    #[serde(default)]
    pub limit: f64,
    #[serde(default)]
    pub percent_used: f64,
    #[serde(default)]
    pub last_updated: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_current: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_trial_limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_trial_current: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_trial_expiry: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bonuses: Option<Vec<BonusUsage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_reset_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_detail: Option<ResourceDetail>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UsageHistoryEntry {
    pub at: i64,
    pub current: f64,
    pub limit: f64,
    pub percent_used: f64,
    pub delta: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_current: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_trial_current: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_trial_limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bonus_current: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bonus_limit: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AccountSubscription {
    #[serde(rename = "type", default = "default_sub_type")]
    pub sub_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days_remaining: Option<i64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_sub_type() -> String {
    "Free".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionPlan {
    pub name: String,
    pub subscription_type: String,
    pub title: String,
    pub amount: f64,
    pub currency: String,
    pub billing_interval: String,
    pub feature_header: String,
    pub features: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manage_url: Option<String>,
    pub plans: Vec<SubscriptionPlan>,
    pub disclaimer: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: String,
    #[serde(default)]
    pub email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default = "default_idp")]
    pub idp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trashed_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_arn: Option<String>,
    #[serde(default)]
    pub credentials: AccountCredentials,
    #[serde(default)]
    pub subscription: AccountSubscription,
    #[serde(default)]
    pub usage: AccountUsage,
    #[serde(default = "default_account_status")]
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub is_active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_active_cli: Option<bool>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub last_used_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_checked_at: Option<i64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_idp() -> String {
    "BuilderId".to_string()
}

fn default_account_status() -> String {
    "unknown".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AccountGroup {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub order: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountStoreData {
    #[serde(default = "default_version_one")]
    pub version: i64,
    #[serde(default)]
    pub accounts: Vec<Account>,
    #[serde(default)]
    pub active_account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<AccountGroup>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_version_one() -> i64 {
    1
}

impl Default for AccountStoreData {
    fn default() -> Self {
        Self {
            version: 1,
            accounts: Vec::new(),
            active_account_id: None,
            groups: None,
            extra: Map::new(),
        }
    }
}

// ============ 出站域名统计 ============

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboundDomainEntry {
    pub host: String,
    pub apex: String,
    pub count: u64,
    pub first_at: i64,
    pub last_at: i64,
    pub sample: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboundRequestEvent {
    pub at: i64,
    pub host: String,
    pub url: String,
}

// ============ 刷新任务日志 ============

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshStepResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshTaskItem {
    pub account_id: String,
    pub email: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<RefreshStepResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<RefreshStepResult>,
    pub at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RefreshStepCount {
    pub ok: i64,
    pub fail: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshTaskLog {
    pub id: String,
    pub kind: String,
    pub trigger: String,
    pub started_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
    pub total: i64,
    pub success: i64,
    pub failed: i64,
    #[serde(default)]
    pub key_count: RefreshStepCount,
    #[serde(default)]
    pub usage_count: RefreshStepCount,
    pub status: String,
    #[serde(default)]
    pub items: Vec<RefreshTaskItem>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

// ============ 账号快照与接口结果 ============

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AccountSnapshot {
    pub email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_arn: Option<String>,
    pub subscription: AccountSubscription,
    pub usage: AccountUsage,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckStatusResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<AccountSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub banned: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct VerifyCredentialsInput {
    pub refresh_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_arn: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshTokenResult {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub synced_to_ide: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_skip_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateApiKeyResult {
    pub api_key: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_prefix: Option<String>,
    pub created_at: i64,
    pub region: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_arn: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refreshed: Option<RefreshTokenResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountApiKeyItem {
    pub key_id: String,
    pub label: String,
    pub key_prefix: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountApiKeyList {
    pub keys: Vec<AccountApiKeyItem>,
    pub region: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refreshed: Option<RefreshTokenResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteApiKeyResult {
    pub key_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refreshed: Option<RefreshTokenResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineLoginCredentials {
    pub access_token: String,
    pub refresh_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    pub region: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_url: Option<String>,
    pub expires_in: i64,
    pub auth_method: String,
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_arn: Option<String>,
}

// ============ 日志系统 ============

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    pub id: u64,
    pub at: i64,
    pub level: String,
    pub category: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LogQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub levels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogCounts {
    pub debug: usize,
    pub info: usize,
    pub warn: usize,
    pub error: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogQueryResult {
    pub entries: Vec<LogEntry>,
    pub matched: usize,
    pub total: usize,
    pub counts: LogCounts,
    pub categories: Vec<String>,
}

// ============ 主动续期 / 托盘 / 登录 ============

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProactiveRenewalPayload {
    pub account_id: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub synced_to_ide: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TraySnapshot {
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub switchable: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub healthy: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_current: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days_remaining: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_life: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserOpenInfo {
    pub private_mode: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuilderIdStartInfo {
    pub private_mode: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser: Option<String>,
    pub user_code: String,
    pub verification_uri: String,
    pub interval: u64,
    pub expires_in: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginPollResult {
    pub completed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credentials: Option<OnlineLoginCredentials>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slow_down: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SocialCallbackPayload {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ============ Kiro IDE / CLI ============

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalKiroCredentials {
    pub access_token: String,
    pub refresh_token: String,
    pub client_id: String,
    pub client_secret: String,
    pub region: String,
    pub auth_method: String,
    pub provider: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KiroActiveToken {
    pub refresh_token: String,
    pub access_token: String,
    pub expires_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SwitchAccountInput {
    pub account_id: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_arn: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchAccountResult {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub token_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_reg_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_arn: Option<String>,
    pub verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct KiroCliLoginInput {
    pub account_id: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_arn: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KiroCliLoginResult {
    pub db_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
    pub keychain_written: bool,
    pub verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_error: Option<String>,
    pub notes: Vec<String>,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KiroCliToolState {
    pub installed: bool,
    pub path: Option<String>,
    pub db_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KiroCrewToolState {
    pub installed: bool,
    pub path: Option<String>,
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KiroToolsInstallInfo {
    pub platform: String,
    pub kiro_cli: KiroCliToolState,
    pub crew: KiroCrewToolState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KiroCliActive {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
}

// ============ 模型与对话测活 ============

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelEffort {
    pub path: Vec<String>,
    pub options: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct KiroModelInfo {
    pub model_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<ModelEffort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_types: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_caching: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ChatTestInput {
    pub account_id: String,
    pub access_token: String,
    pub model_id: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_arn: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_model_request_fields: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ApiKeyChatTestInput {
    pub key_id: String,
    pub model_id: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_model_request_fields: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatRawFrame {
    #[serde(rename = "type")]
    pub frame_type: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatRawAttempt {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_arn: Option<Option<String>>,
    pub request_headers: HashMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    pub headers: HashMap<String, String>,
    pub frames: Vec<ChatRawFrame>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub duration_ms: i64,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatRawTrace {
    pub attempts: Vec<ChatRawAttempt>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatTestResult {
    pub endpoint: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<ChatRawTrace>,
    pub first_byte_ms: i64,
    pub total_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_chars: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatTestResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<ChatTestResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<ChatRawTrace>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatTestChunk {
    pub request_id: String,
    pub delta: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestartIdeResult {
    pub quit: bool,
    pub started: bool,
    pub message: String,
}

// ============ 备份 / 导出 / 应用信息 ============

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupCycle {
    #[serde(rename = "type")]
    pub cycle_type: String,
    pub n: i64,
    pub weekday: i64,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
}

impl Default for BackupCycle {
    fn default() -> Self {
        Self {
            cycle_type: "nMinutes".to_string(),
            n: 30,
            weekday: 1,
            day: 1,
            hour: 12,
            minute: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupScheduleStatus {
    pub last_at: Option<i64>,
    pub last_error: Option<String>,
    pub next_at: Option<i64>,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataBackupSummary {
    pub file: String,
    pub exported_at: i64,
    pub app_version: String,
    pub newer_schema: bool,
    pub accounts: Option<usize>,
    pub api_keys: Option<usize>,
    pub proxy_keys: Option<usize>,
    pub usage_history: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub version: String,
    pub electron: String,
    pub chrome: String,
    pub node: String,
    pub platform: String,
    pub store_path: String,
    pub data_dir: String,
    pub backup_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct XlsxColumn {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decimals: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct XlsxSheet {
    pub name: String,
    pub columns: Vec<XlsxColumn>,
    pub rows: Vec<Vec<Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportBundleFile {
    pub name: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportBundle {
    pub files: Vec<ExportBundleFile>,
}

// ============ 权限与机器码 ============

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellAutoApproveTarget {
    pub kind: String,
    pub label: String,
    pub path: String,
    pub file_exists: bool,
    pub applied: bool,
    pub writable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellAutoApproveStatus {
    pub enabled: bool,
    pub partial: bool,
    pub requires_restart: bool,
    pub has_backup: bool,
    pub external_allow: bool,
    pub deny_conflict: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny_conflict_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    pub targets: Vec<ShellAutoApproveTarget>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MachineIdSnapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dev_device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sqm_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_id_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_machine_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared_device_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineIdLocation {
    pub field: String,
    pub label: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineIdBackup {
    pub saved_at: i64,
    pub ids: MachineIdSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineIdStatus {
    pub current: MachineIdSnapshot,
    pub backup: Option<MachineIdBackup>,
    pub locations: Vec<MachineIdLocation>,
    pub matches_backup: bool,
    pub kiro_missing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineIdActionResult {
    pub status: MachineIdStatus,
    pub ide_closed: bool,
    pub ide_restarted: bool,
    pub warnings: Vec<String>,
}

// ============ 本地反代 ============

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyConfig {
    #[serde(default = "default_proxy_port")]
    pub port: u16,
    #[serde(default)]
    pub allow_lan: bool,
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_key_name")]
    pub default_key_name: String,
    #[serde(default)]
    pub default_key_credit_limit: f64,
    #[serde(default = "default_true")]
    pub require_api_key: bool,
    #[serde(default = "default_account_source")]
    pub account_source: String,
    #[serde(default = "default_account_mode")]
    pub account_mode: String,
    #[serde(default)]
    pub group_ids: Vec<String>,
    #[serde(default)]
    pub account_ids: Vec<String>,
    #[serde(default)]
    pub key_group_ids: Vec<String>,
    #[serde(default)]
    pub key_ids: Vec<String>,
    #[serde(default = "default_proxy_model")]
    pub default_model: String,
    #[serde(default)]
    pub default_effort: String,
    #[serde(default = "default_model_mode")]
    pub model_mode: String,
    #[serde(default = "default_auto")]
    pub endpoint: String,
    #[serde(default = "default_true")]
    pub managed_tool_execution: bool,
    #[serde(default)]
    pub disable_tools: bool,
    #[serde(default = "default_true")]
    pub log_requests: bool,
    #[serde(default)]
    pub log_stream_events: bool,
    #[serde(default = "default_payload_limit", alias = "payloadLimitKB")]
    pub payload_limit_kb: u64,
    #[serde(default = "default_true")]
    pub retry_enabled: bool,
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_retry_delay")]
    pub retry_delay_ms: u64,
    #[serde(default = "default_keep_alive")]
    pub upstream_keep_alive_sec: u64,
    #[serde(default = "default_true")]
    pub heartbeat_enabled: bool,
    #[serde(default = "default_heartbeat")]
    pub heartbeat_interval_sec: u64,
    #[serde(default = "default_true")]
    pub session_sticky: bool,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_proxy_port() -> u16 {
    8990
}
fn default_key_name() -> String {
    "默认".to_string()
}
fn default_true() -> bool {
    true
}
fn default_account_source() -> String {
    "account".to_string()
}
fn default_account_mode() -> String {
    "roundRobin".to_string()
}
fn default_proxy_model() -> String {
    "claude-sonnet-4.5".to_string()
}
fn default_model_mode() -> String {
    "client".to_string()
}
fn default_auto() -> String {
    "auto".to_string()
}
fn default_payload_limit() -> u64 {
    153_600
}
fn default_max_retries() -> u32 {
    3
}
fn default_retry_delay() -> u64 {
    500
}
fn default_keep_alive() -> u64 {
    60
}
fn default_heartbeat() -> u64 {
    15
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            port: 8990,
            allow_lan: false,
            api_key: String::new(),
            default_key_name: "默认".to_string(),
            default_key_credit_limit: 0.0,
            require_api_key: true,
            account_source: "account".to_string(),
            account_mode: "roundRobin".to_string(),
            group_ids: Vec::new(),
            account_ids: Vec::new(),
            key_group_ids: Vec::new(),
            key_ids: Vec::new(),
            default_model: "claude-sonnet-4.5".to_string(),
            default_effort: String::new(),
            model_mode: "client".to_string(),
            endpoint: "auto".to_string(),
            managed_tool_execution: true,
            disable_tools: false,
            log_requests: true,
            log_stream_events: false,
            payload_limit_kb: 153_600,
            retry_enabled: true,
            max_retries: 3,
            retry_delay_ms: 500,
            upstream_keep_alive_sec: 60,
            heartbeat_enabled: true,
            heartbeat_interval_sec: 15,
            session_sticky: true,
            auto_start: false,
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KiroCliEnvStatus {
    pub value: Option<String>,
    pub locations: Vec<String>,
    pub managed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProxyStatus {
    pub running: bool,
    pub port: u16,
    pub base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub requests: u64,
    pub succeeded: u64,
    pub failed: u64,
    pub credits: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProxyStreamEvents {
    pub text: u64,
    pub thinking: u64,
    pub tool_calls: u64,
    pub search_calls: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProxyLogEntry {
    pub id: u64,
    pub at: i64,
    pub protocol: String,
    pub path: String,
    pub stream: bool,
    pub model: String,
    pub kiro_model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_value: Option<String>,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub attempts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_token_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepare_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_headers_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_events: Option<ProxyStreamEvents>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_estimated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credits: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_searches: Option<u64>,
    #[serde(default)]
    pub input_types: Vec<String>,
    #[serde(default)]
    pub output_types: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub retries: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProxyApiKey {
    pub id: String,
    pub name: String,
    pub key: String,
    #[serde(default)]
    pub credit_limit: f64,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProxyKeyStats {
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub failed: u64,
    #[serde(default)]
    pub credits: f64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyKeyUsageRecord {
    pub at: i64,
    pub model: String,
    pub protocol: String,
    pub ok: bool,
    pub credits: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub duration_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProxyKeyUsage {
    pub key_id: String,
    #[serde(default)]
    pub total: ProxyKeyStats,
    #[serde(default)]
    pub by_model: HashMap<String, ProxyKeyStats>,
    #[serde(default)]
    pub by_day: HashMap<String, ProxyKeyStats>,
    #[serde(default)]
    pub recent: Vec<ProxyKeyUsageRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyApiKeyView {
    pub id: String,
    pub name: String,
    pub key: String,
    pub credit_limit: f64,
    pub enabled: bool,
    pub created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
    pub total: ProxyKeyStats,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProxyAccountUsage {
    pub account_id: String,
    pub email: String,
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub failed: u64,
    #[serde(default)]
    pub credits: f64,
    #[serde(default)]
    pub last_used_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_response_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyModelCache {
    pub models: Vec<KiroModelInfo>,
    pub fetched_at: i64,
    pub account_id: String,
    pub account_email: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyClientState {
    pub target: String,
    pub paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_running: Option<bool>,
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_path: Option<bool>,
    pub applied: bool,
    pub has_backup: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

// ============ 网络检测 & 更新 ============

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpInfo {
    pub ip: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteTestResult {
    pub id: String,
    pub url: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAsset {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub current: String,
    pub latest: String,
    pub has_update: bool,
    pub release_url: String,
    pub name: String,
    pub notes: String,
    pub published_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset: Option<UpdateAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    pub phase: String,
    pub version: String,
    pub file_name: String,
    pub received: u64,
    pub total: u64,
    pub speed: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_sha256: Option<String>,
}

// ============ 应用设置 ============

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default = "default_language_setting")]
    pub language: String,
    #[serde(default = "default_primary_color")]
    pub primary_color: String,
    #[serde(default = "default_auto")]
    pub theme_mode: String,
    #[serde(default = "default_layout_mode")]
    pub layout_mode: String,
    #[serde(default = "default_component_size")]
    pub component_size: String,
    #[serde(default = "default_card")]
    pub account_display_mode: String,
    #[serde(default = "default_card")]
    pub key_display_mode: String,
    #[serde(default = "default_json")]
    pub account_export_format: String,
    #[serde(default)]
    pub account_export_fields: Value,
    #[serde(default)]
    pub sidebar_collapsed: bool,
    #[serde(default)]
    pub privacy_mode: bool,
    #[serde(default)]
    pub usage_precision: bool,
    #[serde(default)]
    pub login_private_mode: bool,
    #[serde(default)]
    pub enterprise_start_url: String,
    #[serde(default = "default_region")]
    pub enterprise_region: String,
    #[serde(default = "default_true")]
    pub auto_refresh: bool,
    #[serde(default = "default_true")]
    pub auto_refresh_usage: bool,
    #[serde(default = "default_five")]
    pub key_refresh_interval: u64,
    #[serde(default = "default_five")]
    pub usage_refresh_interval: u64,
    #[serde(default = "default_five")]
    pub concurrency: u64,
    #[serde(default = "default_hundred")]
    pub refresh_throttle_every: u64,
    #[serde(default = "default_thirty")]
    pub refresh_throttle_wait_seconds: u64,
    #[serde(default = "default_true")]
    pub skip_exhausted_account_usage: bool,
    #[serde(default)]
    pub skip_exhausted_account_key: bool,
    #[serde(default = "default_rest")]
    pub usage_api_type: String,
    #[serde(default = "default_fifty")]
    pub import_concurrency: u64,
    #[serde(default = "default_three")]
    pub batch_concurrency: u64,
    #[serde(default)]
    pub proxy_enabled: bool,
    #[serde(default)]
    pub proxy_url: String,
    #[serde(default = "default_true")]
    pub cloud_enabled: bool,
    #[serde(default = "default_cloud_url")]
    pub cloud_url: String,
    #[serde(default)]
    pub cloud_custom_urls: Vec<String>,
    #[serde(default)]
    pub cloud_custom_modes: HashMap<String, String>,
    #[serde(default = "default_true")]
    pub confirm_before_delete: bool,
    #[serde(default = "default_true")]
    pub auto_refresh_api_key_usage: bool,
    #[serde(default = "default_five")]
    pub api_key_usage_refresh_interval: u64,
    #[serde(default = "default_five")]
    pub api_key_refresh_concurrency: u64,
    #[serde(default = "default_hundred")]
    pub api_key_throttle_every: u64,
    #[serde(default = "default_thirty")]
    pub api_key_throttle_wait_seconds: u64,
    #[serde(default = "default_true")]
    pub skip_exhausted_key_usage: bool,
    #[serde(default = "default_management")]
    pub key_usage_api_type: String,
    #[serde(default = "default_true")]
    pub confirm_before_delete_api_key: bool,
    #[serde(default = "default_true")]
    pub backup_enabled: bool,
    #[serde(default)]
    pub backup_cycle: BackupCycle,
    #[serde(default = "default_backup_keep")]
    pub backup_keep: usize,
    #[serde(default = "default_true")]
    pub tray_enabled: bool,
    #[serde(default = "default_minimize")]
    pub close_action: String,
    #[serde(default = "default_true")]
    pub proactive_renewal_enabled: bool,
    #[serde(default)]
    pub gateway_auto_retry_throttle: bool,
    #[serde(default = "default_gateway_retry_statuses")]
    pub gateway_retry_statuses: Vec<u16>,
    #[serde(default = "default_ten")]
    pub gateway_retry_max_attempts: u32,
    #[serde(default = "default_hundred_ms")]
    pub gateway_retry_delay_ms: u64,
    #[serde(default = "default_locale")]
    pub portal_locale: String,
    #[serde(default = "default_kiro_ide_version")]
    pub kiro_ide_version: String,
    #[serde(default = "default_aws_sdk_version")]
    pub aws_sdk_version: String,
    #[serde(default = "default_account_privacy_fields")]
    pub account_privacy_fields: Vec<String>,
    #[serde(default = "default_key_privacy_fields")]
    pub key_privacy_fields: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_language_setting() -> String {
    "zh-CN".to_string()
}
fn default_three() -> u64 {
    3
}
fn default_cloud_url() -> String {
    "https://kiro.life".to_string()
}
fn default_management() -> String {
    "management".to_string()
}
fn default_primary_color() -> String {
    DEFAULT_PRIMARY_COLOR.to_string()
}
fn default_layout_mode() -> String {
    "side".to_string()
}
fn default_component_size() -> String {
    "large".to_string()
}
fn default_card() -> String {
    "card".to_string()
}
fn default_json() -> String {
    "json".to_string()
}
fn default_region() -> String {
    DEFAULT_REGION.to_string()
}
fn default_five() -> u64 {
    5
}
fn default_hundred() -> u64 {
    100
}
fn default_thirty() -> u64 {
    30
}
fn default_rest() -> String {
    "rest".to_string()
}
fn default_fifty() -> u64 {
    50
}
fn default_backup_keep() -> usize {
    DEFAULT_BACKUP_KEEP
}
fn default_minimize() -> String {
    "minimize".to_string()
}
fn default_gateway_retry_statuses() -> Vec<u16> {
    vec![429, 500, 502, 503, 504]
}
fn default_ten() -> u32 {
    10
}
fn default_hundred_ms() -> u64 {
    100
}
fn default_locale() -> String {
    DEFAULT_PORTAL_LOCALE.to_string()
}
fn default_kiro_ide_version() -> String {
    DEFAULT_KIRO_IDE_VERSION.to_string()
}
fn default_aws_sdk_version() -> String {
    DEFAULT_AWS_SDK_VERSION.to_string()
}
fn default_account_privacy_fields() -> Vec<String> {
    vec!["email".into(), "nickname".into(), "note".into()]
}
fn default_key_privacy_fields() -> Vec<String> {
    vec!["apiKey".into(), "email".into(), "note".into()]
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: "system".to_string(),
            primary_color: default_primary_color(),
            theme_mode: "auto".to_string(),
            layout_mode: "side".to_string(),
            component_size: "large".to_string(),
            account_display_mode: "card".to_string(),
            key_display_mode: "card".to_string(),
            account_export_format: "json".to_string(),
            account_export_fields: Value::Object(Map::new()),
            sidebar_collapsed: false,
            privacy_mode: false,
            usage_precision: false,
            login_private_mode: false,
            enterprise_start_url: String::new(),
            enterprise_region: DEFAULT_REGION.to_string(),
            auto_refresh: true,
            auto_refresh_usage: true,
            key_refresh_interval: 5,
            usage_refresh_interval: 5,
            concurrency: 5,
            refresh_throttle_every: 100,
            refresh_throttle_wait_seconds: 30,
            skip_exhausted_account_usage: true,
            skip_exhausted_account_key: false,
            usage_api_type: "rest".to_string(),
            import_concurrency: 50,
            batch_concurrency: 3,
            proxy_enabled: false,
            proxy_url: String::new(),
            cloud_enabled: true,
            cloud_url: default_cloud_url(),
            cloud_custom_urls: Vec::new(),
            cloud_custom_modes: HashMap::new(),
            confirm_before_delete: true,
            auto_refresh_api_key_usage: true,
            api_key_usage_refresh_interval: 5,
            api_key_refresh_concurrency: 5,
            api_key_throttle_every: 100,
            api_key_throttle_wait_seconds: 30,
            skip_exhausted_key_usage: true,
            key_usage_api_type: "management".to_string(),
            confirm_before_delete_api_key: true,
            backup_enabled: true,
            backup_cycle: BackupCycle::default(),
            backup_keep: DEFAULT_BACKUP_KEEP,
            tray_enabled: true,
            close_action: "minimize".to_string(),
            proactive_renewal_enabled: true,
            gateway_auto_retry_throttle: false,
            gateway_retry_statuses: default_gateway_retry_statuses(),
            gateway_retry_max_attempts: 10,
            gateway_retry_delay_ms: 100,
            portal_locale: DEFAULT_PORTAL_LOCALE.to_string(),
            kiro_ide_version: DEFAULT_KIRO_IDE_VERSION.to_string(),
            aws_sdk_version: DEFAULT_AWS_SDK_VERSION.to_string(),
            account_privacy_fields: default_account_privacy_fields(),
            key_privacy_fields: default_key_privacy_fields(),
            extra: Map::new(),
        }
    }
}

// ============ Key 网关 ============

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct KeyEntry {
    pub id: String,
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trashed_at: Option<i64>,
    #[serde(default = "default_region")]
    pub region: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_reset_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_credits: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_credits: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_used_credits: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_total_credits: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bonus_used_credits: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bonus_total_credits: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bonuses: Option<Vec<BonusUsage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_checked_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_chat_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_chat_checked_at: Option<i64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EndpointEntry {
    pub region: String,
    pub endpoint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EndpointSnapshot {
    #[serde(default)]
    pub krs: Vec<EndpointEntry>,
    #[serde(default)]
    pub cps: Vec<EndpointEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayPorts {
    #[serde(default = "default_krs_port")]
    pub krs: u16,
    #[serde(default = "default_cps_port")]
    pub cps: u16,
}

fn default_krs_port() -> u16 {
    19830
}
fn default_cps_port() -> u16 {
    19831
}

impl Default for GatewayPorts {
    fn default() -> Self {
        Self {
            krs: 19830,
            cps: 19831,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyGatewayData {
    #[serde(default = "default_version_one")]
    pub version: i64,
    #[serde(default)]
    pub keys: Vec<KeyEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<AccountGroup>>,
    #[serde(default)]
    pub active_key_id: Option<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_region")]
    pub region: String,
    #[serde(default)]
    pub ports: GatewayPorts,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_endpoints: Option<EndpointSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_path: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for KeyGatewayData {
    fn default() -> Self {
        Self {
            version: 1,
            keys: Vec::new(),
            groups: None,
            active_key_id: None,
            enabled: false,
            region: DEFAULT_REGION.to_string(),
            ports: GatewayPorts::default(),
            original_endpoints: None,
            settings_path: None,
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyModelInfo {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<ModelEffort>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyGatewayConflict {
    pub message: String,
    pub endpoints: Vec<String>,
    pub ports: Vec<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyGatewayReleaseResult {
    pub port: u16,
    pub pids: Vec<u32>,
    pub stopped: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct KeyGatewayStatus {
    pub enabled: bool,
    pub running: bool,
    pub active_key_id: Option<String>,
    pub last_forwarded_key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_forwarded_at: Option<i64>,
    pub observed_in_current_session: bool,
    pub ide_taken_over: bool,
    pub endpoints_hijacked: bool,
    pub region: String,
    pub ports: GatewayPorts,
    pub endpoints_bound: bool,
    pub need_restart: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GatewayCallPoint {
    pub at: i64,
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub succeeded: u64,
    #[serde(default)]
    pub credits: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct KeyGatewayUsageStats {
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub succeeded: u64,
    #[serde(default)]
    pub failed: u64,
    #[serde(default)]
    pub aux_requests: u64,
    #[serde(default)]
    pub aux_failed: u64,
    #[serde(default)]
    pub rpm: u64,
    #[serde(default)]
    pub metered: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metered_unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_request_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct KiroCapability {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    pub supports_key_gateway: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

// ============ 共享业务逻辑辅助 ============

pub fn normalize_subscription_type(title: &str) -> String {
    let t = title.to_uppercase();
    if t.contains("PRO MAX") || t.contains("PRO_MAX") || t.contains("PROMAX") {
        return "Pro_Max".to_string();
    }
    if t.contains("PRO+")
        || t.contains("PRO PLUS")
        || t.contains("PRO_PLUS")
        || t.contains("PROPLUS")
    {
        return "Pro_Plus".to_string();
    }
    if t.contains("POWER") {
        return "Power".to_string();
    }
    if t.contains("TEAMS") {
        return "Teams".to_string();
    }
    if t.contains("STUDENT") {
        return "Student".to_string();
    }
    if t.contains("PRO") {
        return "Pro".to_string();
    }
    "Free".to_string()
}

pub fn normalize_portal_locale(value: Option<&str>) -> String {
    let raw = value.unwrap_or("").trim();
    if raw.is_empty() {
        return DEFAULT_PORTAL_LOCALE.to_string();
    }
    let cleaned: String = raw
        .chars()
        .map(|c| if c == '_' || c.is_whitespace() { '-' } else { c })
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    let mut parts = cleaned.split('-').filter(|s| !s.is_empty());
    let Some(lang) = parts.next() else {
        return DEFAULT_PORTAL_LOCALE.to_string();
    };
    let mut out = vec![lang.to_lowercase()];
    for (idx, part) in parts.enumerate() {
        if idx == 0 && part.len() == 2 {
            out.push(part.to_uppercase());
        } else {
            out.push(part.to_string());
        }
    }
    out.join("-")
}

pub fn accept_language_for(value: Option<&str>) -> String {
    let locale = normalize_portal_locale(value);
    let base = locale.split('-').next().unwrap_or("");
    let mut items = vec![locale.clone()];
    if !base.is_empty() && base != locale {
        items.push(format!("{base};q=0.9"));
    }
    if base != "en" {
        items.push("en;q=0.8".to_string());
    }
    items.join(",")
}

pub fn normalize_kiro_version(value: Option<&str>, fallback: &str) -> String {
    static RE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?$").unwrap());
    let raw = value.unwrap_or("").trim();
    let raw = raw.strip_prefix('v').or_else(|| raw.strip_prefix('V')).unwrap_or(raw);
    if RE.is_match(raw) {
        raw.to_string()
    } else {
        fallback.to_string()
    }
}

pub fn is_credential_rejected(message: &str) -> bool {
    let m = message.to_lowercase();
    if m.contains("invalid_grant") || m.contains("bad credentials") {
        return true;
    }
    if !m.contains("401") && !m.contains("400") {
        return false;
    }
    m.contains("credential") || m.contains("unauthorized") || m.contains("token")
}

pub fn parse_model_effort(schema: &Value) -> Option<ModelEffort> {
    let props = schema.get("properties")?.as_object()?;
    if let Some(effort_node) = props.get("effort") {
        if let Some(opts) = string_enum(effort_node) {
            return Some(ModelEffort {
                path: vec!["effort".to_string()],
                options: opts,
                default: effort_node
                    .get("default")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
            });
        }
    }
    for (group, node) in props {
        if let Some(effort_node) = node.get("properties").and_then(|p| p.get("effort")) {
            if let Some(opts) = string_enum(effort_node) {
                return Some(ModelEffort {
                    path: vec![group.clone(), "effort".to_string()],
                    options: opts,
                    default: effort_node
                        .get("default")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                });
            }
        }
    }
    None
}

fn string_enum(node: &Value) -> Option<Vec<String>> {
    let arr = node.get("enum")?.as_array()?;
    let opts: Vec<String> = arr
        .iter()
        .filter_map(|v| v.as_str().map(|s| s.to_string()))
        .collect();
    if opts.is_empty() {
        None
    } else {
        Some(opts)
    }
}

pub fn build_model_request_fields(effort: Option<&ModelEffort>, value: Option<&str>) -> Option<Value> {
    let effort = effort?;
    let value = value?;
    if !effort.options.iter().any(|o| o == value) || effort.path.is_empty() {
        return None;
    }
    let mut cur = Value::String(value.to_string());
    for key in effort.path.iter().rev() {
        let mut obj = Map::new();
        obj.insert(key.clone(), cur);
        cur = Value::Object(obj);
    }
    Some(cur)
}

pub const QUOTA_EXHAUSTED_REASONS: &[&str] = &[
    "HOURLY_REQUEST_COUNT",
    "DAILY_REQUEST_COUNT",
    "WEEKLY_REQUEST_COUNT",
    "MONTHLY_REQUEST_COUNT",
    "USAGE_LIMIT_REACHED",
    "OVERAGE_REQUEST_LIMIT_EXCEEDED",
    "CONVERSATION_LIMIT_EXCEEDED",
    "CREDIT_BALANCE_EXHAUSTED",
    "INSUFFICIENT_QUOTA",
];

pub const VALID_RETRY_STATUSES: &[u16] = &[429, 500, 502, 503, 504, 408, 402, 403, 409];

pub fn normalize_retry_statuses(list: &[u16]) -> Vec<u16> {
    let mut out = Vec::new();
    for &n in list {
        if VALID_RETRY_STATUSES.contains(&n) && !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

pub fn normalize_backup_cycle(raw: &BackupCycle) -> BackupCycle {
    let valid_types = ["day", "nDays", "hour", "nHours", "nMinutes", "week", "month"];
    let cycle_type = if valid_types.contains(&raw.cycle_type.as_str()) {
        raw.cycle_type.clone()
    } else {
        "nMinutes".to_string()
    };
    let n_max = match cycle_type.as_str() {
        "nDays" => 365,
        "nHours" => 720,
        _ => 10_080,
    };
    let n_min = if cycle_type == "nMinutes" {
        BACKUP_MIN_INTERVAL_MINUTES
    } else {
        1
    };
    BackupCycle {
        cycle_type,
        n: raw.n.clamp(n_min, n_max),
        weekday: raw.weekday.clamp(0, 6),
        day: raw.day.clamp(1, 31),
        hour: raw.hour.clamp(0, 23),
        minute: raw.minute.clamp(0, 59),
    }
}

pub fn normalize_backup_keep(value: usize) -> usize {
    value.clamp(BACKUP_KEEP_MIN, BACKUP_KEEP_MAX)
}

pub fn next_backup_at(cycle: &BackupCycle, anchor_ms: i64) -> i64 {
    use chrono::{Datelike, Duration, Local, NaiveDate, TimeZone, Timelike};
    let c = normalize_backup_cycle(cycle);
    let minute_ms = 60_000i64;
    match c.cycle_type.as_str() {
        "nMinutes" => anchor_ms + c.n * minute_ms,
        _ => {
            let base_dt = Local
                .timestamp_millis_opt(anchor_ms)
                .single()
                .unwrap_or_else(Local::now);
            let date = base_dt.date_naive();
            let make_local = |d: NaiveDate, h: u32, m: u32| -> i64 {
                let naive = d.and_hms_opt(h, m, 0).unwrap();
                Local
                    .from_local_datetime(&naive)
                    .earliest()
                    .or_else(|| Local.from_local_datetime(&naive).latest())
                    .map(|dt| dt.timestamp_millis())
                    .unwrap_or(anchor_ms + 3_600_000)
            };
            match c.cycle_type.as_str() {
                "nHours" => {
                    let mut dt = date
                        .and_hms_opt(base_dt.hour(), c.minute as u32, 0)
                        .unwrap();
                    let mut ts = Local
                        .from_local_datetime(&dt)
                        .earliest()
                        .or_else(|| Local.from_local_datetime(&dt).latest())
                        .map(|d| d.timestamp_millis())
                        .unwrap_or(anchor_ms);
                    while ts <= anchor_ms {
                        dt += Duration::hours(c.n);
                        ts = Local
                            .from_local_datetime(&dt)
                            .earliest()
                            .or_else(|| Local.from_local_datetime(&dt).latest())
                            .map(|d| d.timestamp_millis())
                            .unwrap_or(ts + c.n * 3_600_000);
                    }
                    ts
                }
                "hour" => {
                    let mut dt = base_dt.date_naive().and_hms_opt(
                        base_dt.format("%H").to_string().parse().unwrap_or(0),
                        c.minute as u32,
                        0,
                    ).unwrap();
                    let mut ts = Local
                        .from_local_datetime(&dt)
                        .earliest()
                        .map(|d| d.timestamp_millis())
                        .unwrap_or(anchor_ms);
                    if ts <= anchor_ms {
                        dt += Duration::hours(1);
                        ts = Local
                            .from_local_datetime(&dt)
                            .earliest()
                            .map(|d| d.timestamp_millis())
                            .unwrap_or(ts + 3_600_000);
                    }
                    ts
                }
                "day" => {
                    let mut ts = make_local(date, c.hour as u32, c.minute as u32);
                    if ts <= anchor_ms {
                        ts = make_local(date + Duration::days(1), c.hour as u32, c.minute as u32);
                    }
                    ts
                }
                "nDays" => {
                    let mut ts = make_local(date, c.hour as u32, c.minute as u32);
                    if ts <= anchor_ms {
                        ts = make_local(date + Duration::days(c.n), c.hour as u32, c.minute as u32);
                    }
                    ts
                }
                "week" => {
                    let wd = date.weekday().num_days_from_sunday() as i64;
                    let delta = (c.weekday - wd + 7) % 7;
                    let target_date = date + Duration::days(delta);
                    let mut ts = make_local(target_date, c.hour as u32, c.minute as u32);
                    if ts <= anchor_ms {
                        ts = make_local(
                            target_date + Duration::days(7),
                            c.hour as u32,
                            c.minute as u32,
                        );
                    }
                    ts
                }
                "month" => {
                    let month_last = |y: i32, m: u32| -> u32 {
                        let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
                        NaiveDate::from_ymd_opt(ny, nm, 1)
                            .unwrap()
                            .pred_opt()
                            .unwrap()
                            .day()
                    };
                    let y = date.year();
                    let m = date.month();
                    let d1 = (c.day as u32).min(month_last(y, m));
                    let mut ts = make_local(
                        NaiveDate::from_ymd_opt(y, m, d1).unwrap(),
                        c.hour as u32,
                        c.minute as u32,
                    );
                    if ts <= anchor_ms {
                        let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
                        let d2 = (c.day as u32).min(month_last(ny, nm));
                        ts = make_local(
                            NaiveDate::from_ymd_opt(ny, nm, d2).unwrap(),
                            c.hour as u32,
                            c.minute as u32,
                        );
                    }
                    ts
                }
                _ => anchor_ms + 30 * minute_ms,
            }
        }
    }
}

pub fn group_ids_of_account(a: &Account) -> Vec<String> {
    if let Some(list) = &a.group_ids {
        let mut out = Vec::new();
        for id in list {
            if !id.is_empty() && !out.contains(id) {
                out.push(id.clone());
            }
        }
        return out;
    }
    if let Some(id) = &a.group_id {
        if !id.is_empty() {
            return vec![id.clone()];
        }
    }
    Vec::new()
}

pub fn group_ids_of_key(k: &KeyEntry) -> Vec<String> {
    if let Some(list) = &k.group_ids {
        let mut out = Vec::new();
        for id in list {
            if !id.is_empty() && !out.contains(id) {
                out.push(id.clone());
            }
        }
        return out;
    }
    if let Some(id) = &k.group_id {
        if !id.is_empty() {
            return vec![id.clone()];
        }
    }
    Vec::new()
}

pub fn is_account_trashed(a: &Account) -> bool {
    a.trashed_at.map(|t| t > 0).unwrap_or(false)
}

pub fn is_key_trashed(k: &KeyEntry) -> bool {
    k.trashed_at.map(|t| t > 0).unwrap_or(false)
}

pub const KIRO_SDK_VERSIONS_JSON: &str =
    include_str!("../resources/kiro-sdk-versions.json");

// ============ 云端转发 ============

pub const DEFAULT_CLOUD_URL: &str = "https://kiro.life";
pub const CLOUD_PRESETS: &[(&str, &str)] = &[
    ("https://kiro.life", "relay"),
    ("https://kiro.mom", "direct"),
    ("https://kiro.bar", "direct"),
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CloudConfirmation {
    pub origin: String,
    pub previous: String,
    pub was_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudTestResult {
    pub ok: bool,
    pub origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CloudConsent {
    pub protocol: String,
    pub origin: String,
    pub mode: String,
}

// ============ API 反代（第三方供应商） ============

pub const DEFAULT_RELAY_SERVER_PORT: u16 = 8991;
pub const RELAY_PROTOCOLS: &[&str] = &["anthropic", "openai", "responses"];
pub const RELAY_EFFORT_LEVELS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RelayModel {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub efforts: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RelayFetchedModel {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RelayModelMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub efforts: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consensus_of: Option<usize>,
    #[serde(default)]
    pub sources: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayModelMetaResult {
    pub metadata: HashMap<String, RelayModelMeta>,
    pub models_dev_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models_dev_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RelayProvider {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub website_url: Option<String>,
    pub api_key: String,
    pub base_url: String,
    #[serde(default)]
    pub protocols: Vec<String>,
    #[serde(default)]
    pub models: Vec<RelayModel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RelayProviderInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub website_url: Option<String>,
    pub api_key: String,
    pub base_url: String,
    #[serde(default)]
    pub protocols: Vec<String>,
    #[serde(default)]
    pub models: Vec<RelayModel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RelayState {
    #[serde(default)]
    pub providers: Vec<RelayProvider>,
    pub current_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayModelFetchResult {
    pub models: Vec<RelayFetchedModel>,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayLatencyResult {
    pub url: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayServerConfig {
    #[serde(default = "default_relay_port")]
    pub port: u16,
    #[serde(default)]
    pub disabled: bool,
}

fn default_relay_port() -> u16 {
    DEFAULT_RELAY_SERVER_PORT
}

impl Default for RelayServerConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_RELAY_SERVER_PORT,
            disabled: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RelayServerStatus {
    #[serde(default)]
    pub disabled: bool,
    pub running: bool,
    pub port: u16,
    pub base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RelayCloseResult {
    pub restored: Vec<String>,
    pub failures: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RelayLogEntry {
    pub id: u64,
    pub at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    pub provider_id: String,
    pub provider_name: String,
    pub protocol: String,
    pub path: String,
    pub stream: bool,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_model: Option<String>,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ProxyClientConnection {
    Local,
    Relay {
        #[serde(rename = "providerId")]
        provider_id: String,
    },
}
