use crate::accounts::refresh_account_token;
use crate::kiro::chat::{
    api_key_chat_endpoint, api_key_headers, arn_candidates_for, auth_headers, list_api_key_models,
    list_kiro_models,
};
use crate::kiro::endpoints::{code_whisperer_endpoint, q_endpoint};
use crate::logging::log;
use crate::net::event_stream::{json_of, take_frames};
use crate::net::http_stream;
use crate::proxy::convert::{repair_patch_call, StreamToolCall, ToolNameMap};
use crate::store::{get_proxy_models, set_proxy_models, view_account_data, view_key_data};
use crate::types::{
    group_ids_of_account, group_ids_of_key, is_account_trashed, is_key_trashed, Account, KeyEntry,
    KiroModelInfo, ProxyConfig, ProxyModelCache,
};
use crate::utils::{now_ms, truncate_chars};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use tokio_util::sync::CancellationToken;
use url::Url;

const KIRO_BUILDER_ID_PLACEHOLDER_ARN: &str =
    "arn:aws:codewhisperer:us-east-1:638616132270:profile/AAAACCCCXXXX";
const KIRO_SOCIAL_PROFILE_ARN: &str =
    "arn:aws:codewhisperer:us-east-1:699475941385:profile/EHGA3GRVQMUK";

fn is_social_login(auth_method: Option<&str>, provider: &str) -> bool {
    auth_method == Some("social") || provider == "Github" || provider == "Google"
}

#[derive(Debug, Clone)]
pub struct EndpointSpec {
    pub name: String,
    pub url: String,
}

fn endpoints_for(mode: &str, region: Option<&str>) -> Vec<EndpointSpec> {
    let cw = EndpointSpec {
        name: "codewhisperer".to_string(),
        url: format!("{}/generateAssistantResponse", code_whisperer_endpoint(region)),
    };
    let q = EndpointSpec {
        name: "amazonq".to_string(),
        url: format!("{}/generateAssistantResponse", q_endpoint(region)),
    };
    match mode {
        "codewhisperer" => vec![cw],
        "amazonq" => vec![q],
        _ => vec![q, cw],
    }
}

pub struct UpstreamCallbacks<'a> {
    pub on_text: &'a mut (dyn FnMut(&str) + Send),
    pub on_thinking: &'a mut (dyn FnMut(&str) + Send),
    pub on_tool_call: &'a mut (dyn FnMut(StreamToolCall) + Send),
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TokenUsage {
    pub uncached_input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_write_input_tokens: u64,
}

#[derive(Debug, Clone)]
pub struct UpstreamResult {
    pub account: PoolIdentity,
    pub endpoint: String,
    pub stop_reason: String,
    pub credits: f64,
    pub input_tokens: u64,
    pub token_usage: Option<TokenUsage>,
    pub sticky: &'static str,
    pub tool_calls: u64,
    pub attempts: u32,
    pub retries: Vec<String>,
    pub reported_model: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UpstreamError {
    pub message: String,
    pub status: Option<u16>,
}

impl UpstreamError {
    pub fn new(message: impl Into<String>, status: Option<u16>) -> Self {
        Self {
            message: message.into(),
            status,
        }
    }
}

impl std::fmt::Display for UpstreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

fn is_auth_status(status: Option<u16>) -> bool {
    matches!(status, Some(400 | 401 | 403))
}

fn is_account_unusable(error: &UpstreamError) -> bool {
    static FORBIDDEN_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)suspend|banned|not authorized").unwrap());
    static QUOTA_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)monthly_request_count|reached the limit|quota|suspend").unwrap());

    if matches!(error.status, Some(402 | 401 | 423)) {
        return true;
    }
    if error.status == Some(403) && FORBIDDEN_RE.is_match(&error.message) {
        return true;
    }
    QUOTA_RE.is_match(&error.message)
}

fn aborted(cancel: Option<&CancellationToken>) -> bool {
    cancel.map(|c| c.is_cancelled()).unwrap_or(false)
}

// ============ 账号池 ============

#[derive(Debug, Clone)]
pub enum PoolMember {
    Account {
        id: String,
        email: String,
        account: Account,
    },
    ApiKey {
        id: String,
        email: String,
        key: KeyEntry,
    },
}

impl PoolMember {
    pub fn id(&self) -> &str {
        match self {
            PoolMember::Account { id, .. } | PoolMember::ApiKey { id, .. } => id,
        }
    }

    pub fn email(&self) -> &str {
        match self {
            PoolMember::Account { email, .. } | PoolMember::ApiKey { email, .. } => email,
        }
    }

    pub fn identity(&self) -> PoolIdentity {
        PoolIdentity {
            id: self.id().to_string(),
            email: self.email().to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PoolIdentity {
    pub id: String,
    pub email: String,
}

#[derive(Debug, Clone)]
pub struct AccountPoolOptions {
    pub source: String, // "account" | "apiKey"
    pub mode: String,   // "roundRobin" | "group" | "selected"
    pub group_ids: Vec<String>,
    pub ids: Vec<String>,
}

pub fn pool_options_from(config: &ProxyConfig) -> AccountPoolOptions {
    let api_key = config.account_source == "apiKey";
    AccountPoolOptions {
        source: if api_key {
            "apiKey".to_string()
        } else {
            "account".to_string()
        },
        mode: config.account_mode.clone(),
        group_ids: if api_key {
            config.key_group_ids.clone()
        } else {
            config.group_ids.clone()
        },
        ids: if api_key {
            config.key_ids.clone()
        } else {
            config.account_ids.clone()
        },
    }
}

static CURSORS: OnceLock<Mutex<(usize, usize)>> = OnceLock::new();

fn cursors() -> &'static Mutex<(usize, usize)> {
    CURSORS.get_or_init(|| Mutex::new((0, 0)))
}

fn filter_with_quota<T: Clone>(
    items: Vec<T>,
    used: impl Fn(&T) -> f64,
    limit: impl Fn(&T) -> f64,
) -> Vec<T> {
    let with_quota: Vec<T> = items
        .iter()
        .filter(|item| {
            let max = limit(item);
            max <= 0.0 || used(item) < max
        })
        .cloned()
        .collect();
    if with_quota.is_empty() {
        items
    } else {
        with_quota
    }
}

fn key_label(key: &KeyEntry) -> String {
    if let Some(email) = key.email.as_deref().filter(|s| !s.is_empty()) {
        return email.to_string();
    }
    if let Some(note) = key.note.as_deref().filter(|s| !s.is_empty()) {
        return note.to_string();
    }
    let chars: Vec<char> = key.key.chars().collect();
    let head: String = chars.iter().take(8).collect();
    let tail: String = chars
        .iter()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head}…{tail}")
}

pub fn pool_members(options: &AccountPoolOptions) -> Vec<PoolMember> {
    if options.source == "apiKey" {
        let keys = view_key_data().keys;
        let scoped: Vec<KeyEntry> = keys
            .into_iter()
            .filter(|k| !is_key_trashed(k) && k.key.starts_with("ksk_"))
            .filter(|k| match options.mode.as_str() {
                "group" => {
                    let gids = group_ids_of_key(k);
                    gids.iter().any(|id| options.group_ids.contains(id))
                }
                "selected" => options.ids.contains(&k.id),
                _ => true,
            })
            .collect();
        return filter_with_quota(
            scoped,
            |k| k.used_credits.unwrap_or(0.0),
            |k| k.total_credits.unwrap_or(0.0),
        )
        .into_iter()
        .map(|k| PoolMember::ApiKey {
            id: k.id.clone(),
            email: key_label(&k),
            key: k,
        })
        .collect();
    }

    let accounts = view_account_data().accounts;
    let scoped: Vec<Account> = accounts
        .into_iter()
        .filter(|a| !is_account_trashed(a))
        .filter(|a| match options.mode.as_str() {
            "group" => {
                let gids = group_ids_of_account(a);
                gids.iter().any(|id| options.group_ids.contains(id))
            }
            "selected" => options.ids.contains(&a.id),
            _ => true,
        })
        .collect();
    let usable: Vec<Account> = scoped
        .iter()
        .filter(|a| {
            !a.credentials.refresh_token.is_empty()
                && a.status != "banned"
                && a.status != "expired"
        })
        .cloned()
        .collect();
    let base = if !usable.is_empty() || options.mode != "selected" {
        usable
    } else {
        scoped
    };

    filter_with_quota(base, |a| a.usage.current, |a| a.usage.limit)
        .into_iter()
        .map(|a| PoolMember::Account {
            id: a.id.clone(),
            email: a.email.clone(),
            account: a,
        })
        .collect()
}

pub fn empty_pool_message(options: &AccountPoolOptions) -> String {
    let noun = if options.source == "apiKey" {
        "API Key"
    } else {
        "账号"
    };
    if options.mode == "group" && options.group_ids.is_empty() {
        return format!("请先在「指定分组」里选择{noun}分组");
    }
    if options.mode == "selected" && options.ids.is_empty() {
        return format!("请先在「指定{noun}」里选择{noun}");
    }
    if options.mode == "group" {
        return format!("所选分组里没有可用的{noun}");
    }
    if options.mode == "selected" {
        return format!("指定的{noun}不存在或已被删除");
    }
    format!("没有可用{noun}，请先添加{noun}")
}

fn order_for_request(mut members: Vec<PoolMember>, source: &str) -> Vec<PoolMember> {
    if members.len() <= 1 {
        return members;
    }
    let start = {
        let mut g = cursors().lock().unwrap();
        let cur = if source == "apiKey" {
            let v = g.1;
            g.1 = g.1.wrapping_add(1);
            v
        } else {
            let v = g.0;
            g.0 = g.0.wrapping_add(1);
            v
        };
        cur % members.len()
    };
    members.rotate_left(start);
    members
}

// ============ Token 刷新 ============

const REFRESH_LEAD_MS: i64 = 2 * 60 * 1000;
const MIN_USABLE_MS: i64 = 15 * 1000;

type RefreshSlot = Arc<tokio::sync::Mutex<Option<Result<Account, String>>>>;
static REFRESHING: OnceLock<Mutex<HashMap<String, RefreshSlot>>> = OnceLock::new();

fn refreshing_map() -> &'static Mutex<HashMap<String, RefreshSlot>> {
    REFRESHING.get_or_init(|| Mutex::new(HashMap::new()))
}

pub async fn ensure_token(account: &Account) -> Result<Account, String> {
    if crate::net::direct_renewal_active() && !account.credentials.refresh_token.trim().is_empty() {
        return Ok(account.clone());
    }
    let expires_at = account.credentials.expires_at;
    let left = expires_at - now_ms();
    if !account.credentials.access_token.is_empty() && left > REFRESH_LEAD_MS {
        return Ok(account.clone());
    }
    if !account.credentials.access_token.is_empty() && left > MIN_USABLE_MS {
        let acc = account.clone();
        let email = acc.email.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(e) = refresh_once(acc).await {
                    log("warn", &format!("[Proxy] {email} 后台刷新 token 失败：{e}"));
                }
            });
        }
        return Ok(account.clone());
    }
    refresh_once(account.clone()).await
}

struct RefreshCleanupGuard {
    id: String,
    slot: RefreshSlot,
}

impl Drop for RefreshCleanupGuard {
    fn drop(&mut self) {
        let mut map = refreshing_map().lock().unwrap_or_else(|e| e.into_inner());
        if map
            .get(&self.id)
            .is_some_and(|existing| Arc::ptr_eq(existing, &self.slot))
        {
            map.remove(&self.id);
        }
    }
}

async fn refresh_once(account: Account) -> Result<Account, String> {
    let (slot, leader_guard) = {
        let mut map = refreshing_map().lock().unwrap();
        if let Some(existing) = map.get(&account.id) {
            (existing.clone(), None)
        } else {
            let slot = Arc::new(tokio::sync::Mutex::new(None));
            let guard = slot.clone().try_lock_owned().expect("fresh mutex");
            map.insert(account.id.clone(), slot.clone());
            (slot, Some(guard))
        }
    };

    if let Some(mut guard) = leader_guard {
        let _cleanup = RefreshCleanupGuard {
            id: account.id.clone(),
            slot: slot.clone(),
        };
        let res = do_refresh(&account).await;
        *guard = Some(res.clone());
        drop(_cleanup);
        drop(guard);
        return res;
    }

    let guard = slot.lock().await;
    guard
        .as_ref()
        .cloned()
        .unwrap_or_else(|| Err("刷新任务意外中断".to_string()))
}

async fn do_refresh(account: &Account) -> Result<Account, String> {
    let result = refresh_account_token(account).await?;
    let expires_at = now_ms() + result.expires_in * 1000;
    let access_token = result.access_token;
    let refresh_token = result.refresh_token;

    if let Some(updated) = crate::store::update_account_by_id(&account.id, |existing| {
        existing.credentials.access_token = access_token.clone();
        existing.credentials.refresh_token = refresh_token.clone();
        existing.credentials.expires_at = expires_at;
        existing.status = "active".to_string();
        existing.last_error = None;
    }) {
        return Ok(updated);
    }

    let mut updated = account.clone();
    updated.credentials.access_token = access_token;
    updated.credentials.refresh_token = refresh_token;
    updated.credentials.expires_at = expires_at;
    updated.status = "active".to_string();
    updated.last_error = None;
    Ok(updated)
}

// ============ 模型列表 ============

pub async fn fetch_proxy_models(options: &AccountPoolOptions) -> Result<ProxyModelCache, String> {
    let members = pool_members(options);
    if members.is_empty() {
        return Err(empty_pool_message(options));
    }

    let mut last_error = String::new();
    for member in members.into_iter().take(5) {
        let res: Result<(Vec<KiroModelInfo>, PoolIdentity), String> = match member {
            PoolMember::ApiKey { id, email, key } => {
                match list_api_key_models(&key.key, &key.region).await {
                    Ok(models) => Ok((models, PoolIdentity { id, email })),
                    Err(e) => Err(e),
                }
            }
            PoolMember::Account { account, .. } => match ensure_token(&account).await {
                Ok(ready) => {
                    let owner = PoolIdentity {
                        id: ready.id.clone(),
                        email: ready.email.clone(),
                    };
                    let arn = ready
                        .profile_arn
                        .as_deref()
                        .or(ready.credentials.profile_arn.as_deref());
                    match crate::net::direct_renewal::with_account_session(
                        Some(&ready),
                        list_kiro_models(
                            &ready.credentials.access_token,
                            arn,
                            ready.credentials.region.as_deref(),
                            Some(&ready.idp),
                            ready.credentials.auth_method.as_deref(),
                        ),
                    )
                    .await
                    {
                        Ok(models) => Ok((models, owner)),
                        Err(e) => Err(e),
                    }
                }
                Err(e) => Err(e),
            },
        };

        match res {
            Ok((models, owner)) => {
                if models.is_empty() {
                    last_error = "上游返回了空的模型列表".to_string();
                    continue;
                }
                let mut sorted: Vec<KiroModelInfo> =
                    models.iter().filter(|m| m.model_id == "auto").cloned().collect();
                sorted.extend(models.into_iter().filter(|m| m.model_id != "auto"));
                let cache = ProxyModelCache {
                    models: sorted,
                    fetched_at: now_ms(),
                    account_id: owner.id,
                    account_email: owner.email,
                };
                set_proxy_models(cache.clone());
                return Ok(cache);
            }
            Err(e) => {
                last_error = e;
            }
        }
    }

    Err(format!("拉取模型列表失败：{last_error}"))
}

pub fn cached_model_ids() -> Vec<String> {
    get_proxy_models()
        .map(|c| c.models.into_iter().map(|m| m.model_id).collect())
        .unwrap_or_default()
}

// ============ 事件流解析 ============

struct PendingTool {
    tool_use_id: String,
    name: String,
    raw: String,
}

struct ToolAssembler {
    pending: HashMap<String, PendingTool>,
    order: Vec<String>,
    last_id: String,
}

impl ToolAssembler {
    fn new() -> Self {
        Self {
            pending: HashMap::new(),
            order: Vec::new(),
            last_id: String::new(),
        }
    }

    fn push(
        &mut self,
        data: &Map<String, Value>,
        tool_name_map: &ToolNameMap,
        on_emit: &mut dyn FnMut(StreamToolCall),
    ) {
        let id = data
            .get("toolUseId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.last_id.clone());
        if id.is_empty() {
            return;
        }
        self.last_id = id.clone();

        if !self.pending.contains_key(&id) {
            self.order.push(id.clone());
            self.pending.insert(
                id.clone(),
                PendingTool {
                    tool_use_id: id.clone(),
                    name: String::new(),
                    raw: String::new(),
                },
            );
        }
        let entry = self.pending.get_mut(&id).unwrap();
        if let Some(name) = data.get("name").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            entry.name = name.to_string();
        }
        if let Some(inp_str) = data.get("input").and_then(|v| v.as_str()) {
            entry.raw.push_str(inp_str);
        } else if let Some(inp_obj) = data.get("input").and_then(|v| v.as_object()) {
            entry.raw = serde_json::to_string(inp_obj).unwrap_or_default();
        }

        if data.get("stop").and_then(|v| v.as_bool()) == Some(true) {
            self.flush(&id, tool_name_map, on_emit);
        }
    }

    fn flush(
        &mut self,
        id: &str,
        tool_name_map: &ToolNameMap,
        on_emit: &mut dyn FnMut(StreamToolCall),
    ) {
        let Some(entry) = self.pending.remove(id) else {
            return;
        };
        self.order.retain(|k| k != id);
        let input = if !entry.raw.trim().is_empty() {
            serde_json::from_str::<Value>(&entry.raw)
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default()
        } else {
            Map::new()
        };
        let restored = tool_name_map
            .get(&entry.name)
            .cloned()
            .unwrap_or(entry.name);
        on_emit(StreamToolCall {
            tool_use_id: entry.tool_use_id,
            name: restored,
            input,
        });
    }

    fn flush_all(
        &mut self,
        tool_name_map: &ToolNameMap,
        on_emit: &mut dyn FnMut(StreamToolCall),
    ) {
        let ids: Vec<String> = self.order.clone();
        for id in ids {
            self.flush(&id, tool_name_map, on_emit);
        }
    }
}

fn context_window(model_id: &str) -> u64 {
    static ONE_M_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"4\.[678]|-5(\.\d+)?$").unwrap());

    if let Some(cache) = get_proxy_models() {
        if let Some(known) = cache
            .models
            .iter()
            .find(|m| m.model_id == model_id)
            .and_then(|m| m.max_input_tokens)
        {
            if known > 0 {
                return known;
            }
        }
    }
    if ONE_M_RE.is_match(model_id) {
        1_000_000
    } else {
        200_000
    }
}

struct ParseOutcome {
    stop_reason: String,
    credits: f64,
    input_tokens: u64,
    token_usage: Option<TokenUsage>,
    tool_calls: u64,
    saw_output: bool,
    reported_model: Option<String>,
}

fn parse_token_usage(data: &Map<String, Value>) -> Option<TokenUsage> {
    let raw = data.get("tokenUsage").and_then(|v| v.as_object())?;
    let num = |k: &str| {
        raw.get(k)
            .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0).round() as u64)))
            .unwrap_or(0)
    };
    Some(TokenUsage {
        uncached_input_tokens: num("uncachedInputTokens"),
        output_tokens: num("outputTokens"),
        cache_read_input_tokens: num("cacheReadInputTokens"),
        cache_write_input_tokens: num("cacheWriteInputTokens"),
    })
}

fn find_reported_model(data: &Map<String, Value>) -> Option<String> {
    if let Some(m) = data
        .get("modelId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        return Some(m.to_string());
    }
    for value in data.values() {
        if let Some(obj) = value.as_object() {
            if let Some(inner) = obj
                .get("modelId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                return Some(inner.to_string());
            }
        }
    }
    None
}

async fn parse_stream(
    mut res: reqwest::Response,
    model_id: &str,
    tool_name_map: &ToolNameMap,
    callbacks: &mut UpstreamCallbacks<'_>,
    cancel: Option<&CancellationToken>,
) -> Result<ParseOutcome, UpstreamError> {
    let mut buffer: Vec<u8> = Vec::new();
    let mut stop_reason = String::new();
    let mut credits = 0.0f64;
    let mut context_percent = 0.0f64;
    let mut tool_calls = 0u64;
    let mut saw_output = false;
    let mut reported_model: Option<String> = None;
    let mut token_usage: Option<TokenUsage> = None;
    let mut assembler = ToolAssembler::new();

    loop {
        let next_chunk = match cancel {
            Some(tok) => {
                tokio::select! {
                    _ = tok.cancelled() => return Err(UpstreamError::new("客户端已断开", Some(499))),
                    c = res.chunk() => c,
                }
            }
            None => res.chunk().await,
        };

        let chunk = match next_chunk {
            Ok(Some(b)) => b,
            Ok(None) => break,
            Err(e) => return Err(UpstreamError::new(e.to_string(), None)),
        };

        if buffer.is_empty() {
            buffer = chunk.to_vec();
        } else {
            buffer.extend_from_slice(&chunk);
        }
        let (frames, rest) = take_frames(&buffer);
        buffer = rest;

        for frame in frames {
            let data = json_of(&frame.payload);
            let message_type = frame.headers.get(":message-type").map(String::as_str);
            let event_type = frame.headers.get(":event-type").map(String::as_str);
            let exception_type = frame.headers.get(":exception-type").map(String::as_str);

            if message_type == Some("exception") || exception_type.is_some() {
                let kind = exception_type.unwrap_or("Exception");
                let detail = data.get("message").and_then(|v| v.as_str()).unwrap_or("");
                let msg = if detail.is_empty() {
                    kind.to_string()
                } else {
                    format!("{kind}: {detail}")
                };
                return Err(UpstreamError::new(msg, None));
            }

            if let Some(rm) = find_reported_model(&data) {
                reported_model = Some(rm);
            }

            match event_type {
                Some("assistantResponseEvent") => {
                    if let Some(content) = data
                        .get("content")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        saw_output = true;
                        (callbacks.on_text)(content);
                    }
                }
                Some("reasoningContentEvent") => {
                    let holder = data
                        .get("reasoningContentEvent")
                        .and_then(|v| v.as_object())
                        .unwrap_or(&data);
                    if let Some(text) = holder
                        .get("text")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        saw_output = true;
                        (callbacks.on_thinking)(text);
                    }
                }
                Some("toolUseEvent") => {
                    assembler.push(&data, tool_name_map, &mut |call| {
                        tool_calls += 1;
                        saw_output = true;
                        (callbacks.on_tool_call)(repair_patch_call(call));
                    });
                }
                Some("meteringEvent") => {
                    if let Some(u) = data.get("usage").and_then(|v| v.as_f64()) {
                        credits += u;
                    }
                }
                Some("contextUsageEvent") => {
                    if let Some(pct) = data.get("contextUsagePercentage").and_then(|v| v.as_f64()) {
                        context_percent = pct;
                    }
                }
                Some("metadataEvent") | Some("messageMetadataEvent") => {
                    if let Some(sr) = data
                        .get("stopReason")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        stop_reason = sr.to_string();
                    }
                    if let Some(tu) = parse_token_usage(&data) {
                        token_usage = Some(tu);
                    }
                }
                _ => {}
            }
        }
    }

    assembler.flush_all(tool_name_map, &mut |call| {
        tool_calls += 1;
        saw_output = true;
        (callbacks.on_tool_call)(repair_patch_call(call));
    });

    let input_tokens = if context_percent != 0.0 {
        let win_model = reported_model
            .as_deref()
            .filter(|&m| m != "auto")
            .unwrap_or(model_id);
        ((context_percent * context_window(win_model) as f64) / 100.0).round() as u64
    } else {
        0
    };

    Ok(ParseOutcome {
        stop_reason,
        credits,
        input_tokens,
        token_usage,
        tool_calls,
        saw_output,
        reported_model,
    })
}

// ============ profileArn 缓存与序列化 ============

const ARN_TTL_MS: i64 = 6 * 60 * 60 * 1000;

struct ArnCacheEntry {
    sig: String,
    list: Vec<Option<String>>,
    at: i64,
}

static ARN_CACHE: OnceLock<Mutex<HashMap<String, ArnCacheEntry>>> = OnceLock::new();
static NEEDS_LOOKUP: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn arn_cache() -> &'static Mutex<HashMap<String, ArnCacheEntry>> {
    ARN_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn needs_lookup() -> &'static Mutex<HashSet<String>> {
    NEEDS_LOOKUP.get_or_init(|| Mutex::new(HashSet::new()))
}

fn arn_sig(account: &Account) -> String {
    let arn = account
        .profile_arn
        .as_deref()
        .or(account.credentials.profile_arn.as_deref())
        .unwrap_or("");
    let region = account.credentials.region.as_deref().unwrap_or("");
    let idp = account.idp.as_str();
    let auth_method = account.credentials.auth_method.as_deref().unwrap_or("");
    format!("{arn}|{region}|{idp}|{auth_method}")
}

fn drop_arn_cache(account_id: &str) {
    arn_cache().lock().unwrap().remove(account_id);
    needs_lookup().lock().unwrap().insert(account_id.to_string());
}

fn unique_arns(list: Vec<Option<String>>) -> Vec<Option<String>> {
    let mut out = Vec::new();
    for arn in list {
        if !out.contains(&arn) {
            out.push(arn);
        }
    }
    out
}

fn local_arn_list(account: &Account) -> Option<Vec<Option<String>>> {
    let stored = account
        .profile_arn
        .as_deref()
        .or(account.credentials.profile_arn.as_deref())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if is_social_login(account.credentials.auth_method.as_deref(), &account.idp) {
        return Some(unique_arns(vec![
            stored,
            Some(KIRO_SOCIAL_PROFILE_ARN.to_string()),
            None,
        ]));
    }
    if account.idp == "BuilderId" {
        return Some(unique_arns(vec![
            stored,
            Some(KIRO_BUILDER_ID_PLACEHOLDER_ARN.to_string()),
            None,
        ]));
    }
    if let Some(s) = stored {
        return Some(unique_arns(vec![
            Some(s),
            Some(KIRO_BUILDER_ID_PLACEHOLDER_ARN.to_string()),
            None,
        ]));
    }
    None
}

async fn arn_list_for(account: &Account) -> Vec<Option<String>> {
    let sig = arn_sig(account);
    let now = now_ms();
    {
        let cache = arn_cache().lock().unwrap();
        if let Some(cached) = cache.get(&account.id) {
            if cached.sig == sig && now - cached.at < ARN_TTL_MS {
                return cached.list.clone();
            }
        }
    }

    let skip_local = needs_lookup().lock().unwrap().contains(&account.id);
    if !skip_local {
        if let Some(local) = local_arn_list(account) {
            let mut cache = arn_cache().lock().unwrap();
            cache.insert(
                account.id.clone(),
                ArnCacheEntry {
                    sig,
                    list: local.clone(),
                    at: now,
                },
            );
            return local;
        }
    }

    needs_lookup().lock().unwrap().remove(&account.id);
    let arn_prop = account
        .profile_arn
        .as_deref()
        .or(account.credentials.profile_arn.as_deref());
    let raw_list = arn_candidates_for(
        &account.credentials.access_token,
        arn_prop,
        account.credentials.region.as_deref(),
        Some(&account.idp),
        account.credentials.auth_method.as_deref(),
    )
    .await;
    let list: Vec<Option<String>> = if raw_list.is_empty() {
        vec![None]
    } else {
        raw_list.into_iter().map(Some).collect()
    };

    let now2 = now_ms();
    let mut cache = arn_cache().lock().unwrap();
    cache.retain(|_, v| now2 - v.at < ARN_TTL_MS);
    cache.insert(
        account.id.clone(),
        ArnCacheEntry {
            sig,
            list: list.clone(),
            at: now2,
        },
    );
    list
}

fn with_profile_arn_json(
    payload: &Map<String, Value>,
    base_cache: &mut Option<String>,
    arn: Option<&str>,
) -> String {
    if payload.contains_key("profileArn") {
        let mut next = payload.clone();
        if let Some(a) = arn.filter(|s| !s.is_empty()) {
            next.insert("profileArn".to_string(), Value::String(a.to_string()));
        } else {
            next.remove("profileArn");
        }
        return serde_json::to_string(&next).unwrap_or_else(|_| "{}".to_string());
    }

    let base = base_cache.get_or_insert_with(|| {
        serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string())
    });
    let Some(a) = arn.filter(|s| !s.is_empty()) else {
        return base.clone();
    };
    if base == "{}" || !base.starts_with('{') || !base.ends_with('}') {
        let mut next = payload.clone();
        next.insert("profileArn".to_string(), Value::String(a.to_string()));
        return serde_json::to_string(&next).unwrap_or_else(|_| "{}".to_string());
    }
    let arn_json = serde_json::to_string(a).unwrap_or_else(|_| "\"\"".to_string());
    format!("{},\"profileArn\":{arn_json}}}", &base[..base.len() - 1])
}

// ============ 主流程 ============

pub struct CallOptions<'a> {
    pub payload: Map<String, Value>,
    pub model_id: String,
    pub tool_name_map: ToolNameMap,
    pub endpoint: String,
    pub pool: AccountPoolOptions,
    pub session_key: Option<&'a str>,
    pub retry_enabled: bool,
    pub max_retries: u32,
    pub retry_delay_ms: u64,
    pub cancel: Option<CancellationToken>,
    pub can_retry: &'a (dyn Fn() -> bool + Send + Sync),
    pub on_attempt: Option<&'a mut (dyn FnMut(&PoolIdentity, u32) + Send)>,
    pub on_reset_attempt: Option<&'a mut (dyn FnMut() + Send)>,
    pub on_timing: Option<&'a mut (dyn FnMut(&'static str) + Send)>,
    pub on_request_bytes: Option<&'a mut (dyn FnMut(usize) + Send)>,
    pub on_endpoint: Option<&'a mut (dyn FnMut(&str) + Send)>,
}

enum MemberAuth {
    ApiKey { key: String },
    OAuth { access_token: String },
}

struct PreparedMember {
    identity: PoolIdentity,
    auth: MemberAuth,
    arn_list: Vec<Option<String>>,
    endpoints: Vec<EndpointSpec>,
    direct_session: Option<crate::net::direct_renewal::AccountSession>,
}

impl PreparedMember {
    fn headers(&self) -> Vec<(String, String)> {
        match &self.auth {
            MemberAuth::ApiKey { key } => api_key_headers(key)
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            MemberAuth::OAuth { access_token } => auth_headers(access_token)
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        }
    }
}

async fn prepare_member(member: &PoolMember, endpoint: &str) -> Result<PreparedMember, String> {
    match member {
        PoolMember::ApiKey { id, email, key } => Ok(PreparedMember {
            identity: PoolIdentity {
                id: id.clone(),
                email: email.clone(),
            },
            auth: MemberAuth::ApiKey {
                key: key.key.clone(),
            },
            arn_list: vec![None],
            endpoints: vec![EndpointSpec {
                name: "kiro-runtime".to_string(),
                url: api_key_chat_endpoint(&key.region),
            }],
            direct_session: None,
        }),
        PoolMember::Account { account, .. } => {
            let ready = ensure_token(account).await?;
            let direct_session = crate::net::direct_renewal::AccountSession::from_account(Some(&ready));
            let arn_list = crate::net::direct_renewal::in_session(
                direct_session.clone(),
                arn_list_for(&ready),
            )
            .await;
            Ok(PreparedMember {
                identity: PoolIdentity {
                    id: ready.id.clone(),
                    email: ready.email.clone(),
                },
                auth: MemberAuth::OAuth {
                    access_token: ready.credentials.access_token.clone(),
                },
                arn_list: if arn_list.is_empty() {
                    vec![None]
                } else {
                    arn_list
                },
                endpoints: endpoints_for(endpoint, ready.credentials.region.as_deref()),
                direct_session,
            })
        }
    }
}

enum AttemptOutcome {
    Ok {
        endpoint: String,
        outcome: ParseOutcome,
    },
    Err(UpstreamError),
}

async fn attempt_once(
    prepared: &PreparedMember,
    options: &mut CallOptions<'_>,
    callbacks: &mut UpstreamCallbacks<'_>,
    base_json_cache: &mut Option<String>,
) -> Result<AttemptOutcome, UpstreamError> {
    let mut last_error = UpstreamError::new("没有可用端点", None);

    for arn in &prepared.arn_list {
        let body = with_profile_arn_json(&options.payload, base_json_cache, arn.as_deref());
        if let Some(cb) = options.on_request_bytes.as_deref_mut() {
            cb(body.len());
        }

        for endpoint in &prepared.endpoints {
            if aborted(options.cancel.as_ref()) {
                return Err(UpstreamError::new("客户端已断开", Some(499)));
            }
            if let Some(cb) = options.on_reset_attempt.as_deref_mut() {
                cb();
            }

            let hdrs = prepared.headers();
            let hdr_refs: Vec<(&str, &str)> = hdrs
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();

            let stream_res = http_stream(
                &endpoint.url,
                "POST",
                &hdr_refs,
                Some(body.as_bytes().to_vec()),
                30_000,
                options.cancel.clone(),
            )
            .await;

            let attempt_err: UpstreamError = match stream_res {
                Ok(res) => {
                    let status = res.status().as_u16();
                    if !res.status().is_success() {
                        let raw = res.text().await.unwrap_or_default();
                        let preview = if raw.is_empty() {
                            "没有响应体".to_string()
                        } else {
                            truncate_chars(&raw, 300)
                        };
                        UpstreamError::new(format!("HTTP {status}: {preview}"), Some(status))
                    } else {
                        if let Some(cb) = options.on_timing.as_deref_mut() {
                            cb("headers");
                        }
                        if let Some(cb) = options.on_endpoint.as_deref_mut() {
                            if let Ok(u) = Url::parse(&endpoint.url) {
                                if let Some(h) = u.host_str() {
                                    cb(h);
                                }
                            }
                        }
                        match parse_stream(
                            res,
                            &options.model_id,
                            &options.tool_name_map,
                            callbacks,
                            options.cancel.as_ref(),
                        )
                        .await
                        {
                            Ok(outcome) => {
                                if !outcome.saw_output {
                                    UpstreamError::new(
                                        "上游返回了空响应，账号可能没有该模型的权限或额度已用尽",
                                        None,
                                    )
                                } else {
                                    return Ok(AttemptOutcome::Ok {
                                        endpoint: endpoint.name.clone(),
                                        outcome,
                                    });
                                }
                            }
                            Err(e) => e,
                        }
                    }
                }
                Err(msg) => UpstreamError::new(msg, None),
            };

            if aborted(options.cancel.as_ref()) {
                return Err(UpstreamError::new("客户端已断开", Some(499)));
            }
            if !(options.can_retry)() {
                return Err(attempt_err);
            }
            let auth_err = is_auth_status(attempt_err.status);
            last_error = attempt_err;
            if auth_err {
                break;
            }
        }

        if !is_auth_status(last_error.status) {
            break;
        }
    }

    Ok(AttemptOutcome::Err(last_error))
}

const MEMBER_CAP: usize = 20;

pub async fn call_upstream(
    options: &mut CallOptions<'_>,
    callbacks: &mut UpstreamCallbacks<'_>,
) -> Result<UpstreamResult, UpstreamError> {
    static PROFILE_ARN_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)profilearn").unwrap());

    let rotated = order_for_request(pool_members(&options.pool), &options.pool.source);
    if rotated.is_empty() {
        return Err(UpstreamError::new(
            empty_pool_message(&options.pool),
            Some(503),
        ));
    }

    let session_key = options.session_key;
    let (members, affinity_outcome, bound_id) = match session_key {
        Some(sk) => crate::proxy::session::order_by_session(rotated, sk, |m| m.id()),
        None => (rotated, "off", None),
    };

    let per_member = if options.retry_enabled {
        options.max_retries
    } else {
        0
    };
    let delay = options.retry_delay_ms;
    let mut retries: Vec<String> = Vec::new();
    let mut attempts = 0u32;
    let mut last_error = UpstreamError::new("没有可用账号", Some(503));
    let mut base_json_cache: Option<String> = None;

    let capped_len = members.len().min(MEMBER_CAP);
    for (index, member) in members.into_iter().take(MEMBER_CAP).enumerate() {
        if aborted(options.cancel.as_ref()) {
            return Err(UpstreamError::new("客户端已断开", Some(499)));
        }
        let is_last = index == capped_len - 1;

        let prepared = match prepare_member(&member, &options.endpoint).await {
            Ok(p) => p,
            Err(e) => {
                last_error = UpstreamError::new(format!("刷新凭证失败：{e}"), Some(401));
                retries.push(format!("{}：刷新凭证失败，换下一个账号", member.email()));
                continue;
            }
        };

        if let Some(cb) = options.on_timing.as_deref_mut() {
            cb("prepared");
        }

        for round in 0u32.. {
            attempts += 1;
            if let Some(cb) = options.on_attempt.as_deref_mut() {
                cb(&prepared.identity, attempts);
            }

            let res = crate::net::direct_renewal::in_session(
                prepared.direct_session.clone(),
                attempt_once(prepared_ref(&prepared), options, callbacks, &mut base_json_cache),
            )
            .await?;
            match res {
                AttemptOutcome::Ok { endpoint, outcome } => {
                    if let Some(sk) = session_key {
                        crate::proxy::session::bind_session(sk, member.id());
                    }
                    let sticky = if affinity_outcome == "hit"
                        && bound_id.as_deref() != Some(member.id())
                    {
                        "reassign"
                    } else {
                        affinity_outcome
                    };
                    let stop_reason = if !outcome.stop_reason.is_empty() {
                        outcome.stop_reason
                    } else if outcome.tool_calls > 0 {
                        "tool_use".to_string()
                    } else {
                        "end_turn".to_string()
                    };
                    return Ok(UpstreamResult {
                        account: prepared.identity,
                        endpoint,
                        stop_reason,
                        credits: outcome.credits,
                        reported_model: outcome.reported_model,
                        input_tokens: outcome.input_tokens,
                        token_usage: outcome.token_usage,
                        sticky,
                        tool_calls: outcome.tool_calls,
                        attempts,
                        retries,
                    });
                }
                AttemptOutcome::Err(err) => {
                    let brief = truncate_chars(&err.message, 120);
                    let status = err.status;
                    let msg = err.message.clone();
                    last_error = err;

                    if status == Some(400) && !PROFILE_ARN_RE.is_match(&msg) {
                        return Err(last_error);
                    }

                    if is_account_unusable(&last_error) || is_auth_status(status) {
                        if let Some(sk) = session_key {
                            if bound_id.as_deref() == Some(member.id()) {
                                crate::proxy::session::unbind_session(sk);
                            }
                        }
                        if is_auth_status(status) && matches!(member, PoolMember::Account { .. }) {
                            drop_arn_cache(member.id());
                        }
                        retries.push(format!("{}：{brief}，换下一个账号", member.email()));
                        break;
                    }

                    if !options.retry_enabled {
                        return Err(last_error);
                    }

                    if round < per_member {
                        retries.push(format!(
                            "{}：{brief}，第 {}/{} 次重试",
                            member.email(),
                            round + 1,
                            per_member
                        ));
                        if delay > 0 {
                            if let Some(ref tok) = options.cancel {
                                tokio::select! {
                                    _ = tok.cancelled() => return Err(UpstreamError::new("客户端已断开", Some(499))),
                                    _ = tokio::time::sleep(std::time::Duration::from_millis(delay)) => {}
                                }
                            } else {
                                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                            }
                        }
                        if aborted(options.cancel.as_ref()) {
                            return Err(UpstreamError::new("客户端已断开", Some(499)));
                        }
                        continue;
                    }

                    if per_member > 0 {
                        retries.push(format!(
                            "{}：重试 {} 次仍失败，换下一个账号",
                            member.email(),
                            per_member
                        ));
                    } else {
                        retries.push(format!("{}：{brief}，换下一个账号", member.email()));
                    }
                    if !is_last && delay > 0 {
                        if let Some(ref tok) = options.cancel {
                            tokio::select! {
                                _ = tok.cancelled() => return Err(UpstreamError::new("客户端已断开", Some(499))),
                                _ = tokio::time::sleep(std::time::Duration::from_millis(delay)) => {}
                            }
                        } else {
                            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                        }
                    }
                    break;
                }
            }
        }
    }

    Err(last_error)
}

fn prepared_ref(p: &PreparedMember) -> &PreparedMember {
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn encode_string_header(buf: &mut Vec<u8>, name: &str, value: &str) {
        buf.push(name.len() as u8);
        buf.extend_from_slice(name.as_bytes());
        buf.push(7); // string header type
        buf.extend_from_slice(&(value.len() as u16).to_be_bytes());
        buf.extend_from_slice(value.as_bytes());
    }

    fn encode_event_frame(headers: &[(&str, &str)], payload: &Value) -> Vec<u8> {
        let mut h = Vec::new();
        for (k, v) in headers {
            encode_string_header(&mut h, k, v);
        }
        let body = serde_json::to_vec(payload).unwrap();
        let total_len = 12 + h.len() + body.len() + 4;
        let mut frame = Vec::with_capacity(total_len);
        frame.extend_from_slice(&(total_len as u32).to_be_bytes());
        frame.extend_from_slice(&(h.len() as u32).to_be_bytes());
        frame.extend_from_slice(&0u32.to_be_bytes()); // prelude CRC (ignored by parser)
        frame.extend_from_slice(&h);
        frame.extend_from_slice(&body);
        frame.extend_from_slice(&0u32.to_be_bytes()); // message CRC (ignored by parser)
        frame
    }

    async fn serve_event_stream(frames: Vec<u8>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut req_buf = vec![0u8; 4096];
                let _ = stream.read(&mut req_buf).await;
                let resp_head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.amazon.eventstream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    frames.len()
                );
                let _ = stream.write_all(resp_head.as_bytes()).await;
                let _ = stream.write_all(&frames).await;
                let _ = stream.flush().await;
            }
        });
        format!("http://{addr}/generateAssistantResponse")
    }

    // P1-03 + N4: Real HTTP EventStream mock where attempt 1 emits partial text + managed search
    // then fails with an exception frame; attempt 2 succeeds cleanly after on_reset_attempt.
    #[tokio::test]
    async fn attempt_once_resets_partial_output_and_search_calls_on_retry() {
        let mut bad_frames = Vec::new();
        bad_frames.extend_from_slice(&encode_event_frame(
            &[
                (":message-type", "event"),
                (":event-type", "assistantResponseEvent"),
            ],
            &serde_json::json!({ "content": "partial-draft-" }),
        ));
        bad_frames.extend_from_slice(&encode_event_frame(
            &[
                (":message-type", "event"),
                (":event-type", "toolUseEvent"),
            ],
            &serde_json::json!({
                "toolUseId": "ws_stale",
                "name": "web_search",
                "input": r#"{"query":"stale"}"#,
                "stop": true
            }),
        ));
        bad_frames.extend_from_slice(&encode_event_frame(
            &[
                (":message-type", "exception"),
                (":exception-type", "InternalServerException"),
            ],
            &serde_json::json!({ "message": "upstream boom" }),
        ));

        let mut ok_frames = Vec::new();
        ok_frames.extend_from_slice(&encode_event_frame(
            &[
                (":message-type", "event"),
                (":event-type", "assistantResponseEvent"),
            ],
            &serde_json::json!({ "content": "clean-final" }),
        ));
        ok_frames.extend_from_slice(&encode_event_frame(
            &[
                (":message-type", "event"),
                (":event-type", "metadataEvent"),
            ],
            &serde_json::json!({ "stopReason": "end_turn" }),
        ));

        let url1 = serve_event_stream(bad_frames).await;
        let url2 = serve_event_stream(ok_frames).await;

        let prepared = PreparedMember {
            identity: PoolIdentity {
                id: "acc-1".to_string(),
                email: "a@example.com".to_string(),
            },
            auth: MemberAuth::OAuth {
                access_token: "tok".to_string(),
            },
            arn_list: vec![None],
            endpoints: vec![
                EndpointSpec {
                    name: "mock-fail".to_string(),
                    url: url1,
                },
                EndpointSpec {
                    name: "mock-ok".to_string(),
                    url: url2,
                },
            ],
            direct_session: None,
        };

        let staged_text = Arc::new(Mutex::new(String::new()));
        let staged_searches = Arc::new(Mutex::new(Vec::<String>::new()));
        let reset_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let st_t = staged_text.clone();
        let st_s = staged_searches.clone();
        let rc = reset_count.clone();
        let st_t_reset = staged_text.clone();
        let st_s_reset = staged_searches.clone();

        let mut on_text = move |delta: &str| {
            st_t.lock().unwrap().push_str(delta);
        };
        let mut on_thinking = |_delta: &str| {};
        let mut on_tool_call = move |call: StreamToolCall| {
            if call.name == "web_search" {
                st_s.lock().unwrap().push(call.tool_use_id);
            }
        };
        let mut on_reset = move || {
            rc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            st_t_reset.lock().unwrap().clear();
            st_s_reset.lock().unwrap().clear();
        };
        let can_retry = || true;

        let mut opts = CallOptions {
            payload: Map::new(),
            model_id: "claude-sonnet-4.5".to_string(),
            tool_name_map: ToolNameMap::new(),
            endpoint: "auto".to_string(),
            pool: AccountPoolOptions {
                source: "account".to_string(),
                mode: "roundRobin".to_string(),
                group_ids: Vec::new(),
                ids: Vec::new(),
            },
            session_key: None,
            retry_enabled: true,
            max_retries: 1,
            retry_delay_ms: 0,
            cancel: None,
            can_retry: &can_retry,
            on_attempt: None,
            on_reset_attempt: Some(&mut on_reset),
            on_timing: None,
            on_request_bytes: None,
            on_endpoint: None,
        };
        let mut cbs = UpstreamCallbacks {
            on_text: &mut on_text,
            on_thinking: &mut on_thinking,
            on_tool_call: &mut on_tool_call,
        };
        let mut cache = None;
        let outcome = attempt_once(&prepared, &mut opts, &mut cbs, &mut cache)
            .await
            .expect("attempt_once should succeed on second endpoint");
        assert!(matches!(outcome, AttemptOutcome::Ok { endpoint, .. } if endpoint == "mock-ok"));
        assert_eq!(reset_count.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(*staged_text.lock().unwrap(), "clean-final");
        assert!(staged_searches.lock().unwrap().is_empty());
    }

    // P1-09: Dropping/cancelling the refresh leader releases slot & removes map entry cleanly.
    #[tokio::test]
    async fn refresh_cleanup_guard_clears_slot_on_cancel() {
        let test_id = format!("cancel-test-{}", uuid::Uuid::new_v4().simple());
        let slot: RefreshSlot = Arc::new(tokio::sync::Mutex::new(None));
        let leader_guard = slot.clone().try_lock_owned().unwrap();
        refreshing_map()
            .lock()
            .unwrap()
            .insert(test_id.clone(), slot.clone());

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let leader_id = test_id.clone();
        let leader_slot = slot.clone();
        let leader = tokio::spawn(async move {
            let _guard = leader_guard;
            let _cleanup = RefreshCleanupGuard {
                id: leader_id,
                slot: leader_slot,
            };
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        });

        started_rx.await.unwrap();
        let follower_slot = slot.clone();
        let follower = tokio::spawn(async move {
            let g = follower_slot.lock().await;
            g.clone().unwrap_or_else(|| Err("刷新任务意外中断".to_string()))
        });

        // Cancel the leader future while follower waits.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        leader.abort();
        let _ = leader.await;

        let follower_res = tokio::time::timeout(std::time::Duration::from_secs(2), follower)
            .await
            .expect("follower must unblock when leader is cancelled")
            .unwrap();
        assert!(follower_res.is_err());
        assert!(
            !refreshing_map().lock().unwrap().contains_key(&test_id),
            "cleanup guard must remove cancelled slot from refreshing_map"
        );
    }
}
