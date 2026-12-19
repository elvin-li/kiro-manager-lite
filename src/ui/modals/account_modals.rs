// 账户模块全套模态窗（添加/编辑/文件与文本导入/导出/对话测活/API Key/订阅/趋势/批量操作/分组/模型）
use crate::accounts::online_login::{
    cancel_login, complete_social_login, poll_builder_id_login, poll_enterprise_login,
    start_builder_id_login, start_enterprise_login, start_social_login,
};
use crate::accounts::usage_history::{append_usage_point, clear_usage_history, get_usage_history};
use crate::accounts::{check_account_status, refresh_account_token, verify_credentials};
use crate::desktop::browser::open_url;
use crate::desktop::portal::open_in_app_url;
use crate::events::{toast, AppEvent};
use crate::export::{export_to_file, export_to_xlsx, export_to_zip};
use crate::gateway::scheduler::sync_keys_batch;
use crate::gateway::{add_key, import_keys, sync_key};
use crate::i18n::{tr, tr_fmt};
use crate::kiro::api_key::{create_account_api_key, delete_account_api_key, list_account_api_keys};
use crate::kiro::auth::read_local_kiro_credentials;
use crate::kiro::chat::{list_kiro_models, stream_kiro_chat};
use crate::kiro::subscription::{
    create_subscription_checkout, get_subscription_entry, list_subscription_plans,
};
use crate::runtime::spawn;
use crate::store::{get_account_data, get_account_data_arc, get_settings, set_account_data, set_settings};
use crate::types::{
    build_model_request_fields, group_ids_of_account, is_account_trashed, Account,
    AccountApiKeyItem, AccountCredentials, AccountGroup, AccountSnapshot, AccountStoreData,
    ChatRawTrace, ChatTestInput, ChatTestResult, CreateApiKeyResult, KiroModelInfo,
    OnlineLoginCredentials, SubscriptionEntry, SubscriptionPlan, UsageHistoryEntry,
    VerifyCredentialsInput, XlsxColumn, XlsxSheet, DEFAULT_REGION,
};
use crate::ui::helpers::{
    copy_to_clipboard, display_email, format_bytes, format_credits, format_credits_pair,
    format_full_datetime, format_rate, mask_key, subscription_badge,
};
use crate::ui::icons::{paint_icon, Icon};
use crate::ui::theme::{TagColor, ThemePalette};
use crate::ui::transfer::{
    build_export_content, build_import_items_json, build_split_bundle, bundle_filename,
    default_export_fields, export_filename, export_stamp, failed_items_filename, is_social_idp,
    normalize_export_fields, normalize_idp, parse_import_content, AccountImportItem,
    ExportFieldSelection, ExportFormat,
};
use crate::ui::views::accounts::{
    apply_snapshot_to_account, request_open_kiro_tools_check, set_pending_batch_query,
    KiroToolsMode,
};
use crate::ui::views::context::{AccountModalRequest, UiShared};
use crate::ui::widgets::{
    ant_button, ant_checkbox, ant_switch, ant_tag, chip_toggle, hover_shadow, line_chart,
    modal_window, section_card, strong, BtnKind, BtnSize, LinePoint,
};
use crate::utils::now_ms;
use egui::{Align, Color32, CornerRadius, Frame, Id, Layout, Margin, RichText, Sense, Shadow, Stroke, Vec2};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const REGIONS: &[(&str, &str)] = &[
    ("us-east-1", "us-east-1 (N. Virginia)"),
    ("us-west-2", "us-west-2 (Oregon)"),
    ("eu-central-1", "eu-central-1 (Frankfurt)"),
    ("eu-west-1", "eu-west-1 (Ireland)"),
    ("ap-northeast-1", "ap-northeast-1 (Tokyo)"),
    ("ap-southeast-1", "ap-southeast-1 (Singapore)"),
    ("ap-southeast-2", "ap-southeast-2 (Sydney)"),
];

// ============ 1. 添加账号弹窗状态 ============

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddStep {
    Method,
    Online,
    Enterprise,
    Waiting,
    Oidc,
    Local,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnlineKind {
    Google,
    Github,
    BuilderId,
    Enterprise,
}

enum AddMsg {
    OnlineStarted {
        kind: OnlineKind,
        auth_url: String,
        user_code: Option<String>,
        browser: Option<String>,
    },
    OnlineFailed(String),
    CredsCompleted(OnlineLoginCredentials),
    LocalLoaded(Result<crate::types::LocalKiroCredentials, String>),
    Saved(Result<(String, bool), String>),
}

struct AddModalState {
    step: AddStep,
    private_mode: bool,
    region: String,
    enterprise_start_url: String,
    waiting_kind: OnlineKind,
    waiting_url: String,
    waiting_code: Option<String>,
    waiting_browser: Option<String>,
    waiting_status: String,
    waiting_error: Option<String>,
    cancel_flag: Arc<AtomicBool>,
    // OIDC / Local fields
    provider: String,
    refresh_token: String,
    client_id: String,
    client_secret: String,
    nickname: String,
    password: String,
    submitting: bool,
    error: Option<String>,
    msg_queue: Arc<Mutex<Vec<AddMsg>>>,
}

impl AddModalState {
    fn new() -> Self {
        let s = get_settings();
        Self {
            step: AddStep::Method,
            private_mode: s.login_private_mode,
            region: if s.enterprise_region.is_empty() {
                DEFAULT_REGION.to_string()
            } else {
                s.enterprise_region
            },
            enterprise_start_url: s.enterprise_start_url,
            waiting_kind: OnlineKind::BuilderId,
            waiting_url: String::new(),
            waiting_code: None,
            waiting_browser: None,
            waiting_status: String::new(),
            waiting_error: None,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            provider: "BuilderId".to_string(),
            refresh_token: String::new(),
            client_id: String::new(),
            client_secret: String::new(),
            nickname: String::new(),
            password: String::new(),
            submitting: false,
            error: None,
            msg_queue: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn start_online(&mut self, kind: OnlineKind) {
        self.cancel_flag.store(true, Ordering::Relaxed);
        cancel_login();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Arc::clone(&cancel);
        self.waiting_kind = kind;
        self.waiting_url.clear();
        self.waiting_code = None;
        self.waiting_browser = None;
        self.waiting_error = None;
        self.waiting_status = "正在启动授权流程…".to_string();
        self.step = AddStep::Waiting;

        let queue = Arc::clone(&self.msg_queue);
        let region = self.region.clone();
        let priv_mode = self.private_mode;
        let start_url = self.enterprise_start_url.trim().to_string();

        spawn(async move {
            match kind {
                OnlineKind::Google | OnlineKind::Github => {
                    let prov = if kind == OnlineKind::Google { "Google" } else { "Github" };
                    match start_social_login(prov, Some(priv_mode)).await {
                        Ok(info) => {
                            if let Ok(mut q) = queue.lock() {
                                q.push(AddMsg::OnlineStarted {
                                    kind,
                                    auth_url: info.login_url,
                                    user_code: None,
                                    browser: info.browser,
                                });
                            }
                        }
                        Err(e) => {
                            if let Ok(mut q) = queue.lock() {
                                q.push(AddMsg::OnlineFailed(e));
                            }
                        }
                    }
                }
                OnlineKind::BuilderId => {
                    match start_builder_id_login(Some(&region), Some(priv_mode)).await {
                        Ok(info) => {
                            let interval = info.interval.max(2);
                            if let Ok(mut q) = queue.lock() {
                                q.push(AddMsg::OnlineStarted {
                                    kind,
                                    auth_url: info.verification_uri,
                                    user_code: Some(info.user_code),
                                    browser: info.browser,
                                });
                            }
                            crate::events::repaint();
                            let mut delay = interval;
                            while !cancel.load(Ordering::Relaxed) {
                                tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                                if cancel.load(Ordering::Relaxed) {
                                    break;
                                }
                                match poll_builder_id_login().await {
                                    Ok(res) if res.completed => {
                                        if let Some(creds) = res.credentials {
                                            if let Ok(mut q) = queue.lock() {
                                                q.push(AddMsg::CredsCompleted(creds));
                                            }
                                        }
                                        break;
                                    }
                                    Ok(res) => {
                                        if res.slow_down == Some(true) {
                                            delay = (delay + 2).min(15);
                                        }
                                    }
                                    Err(e) => {
                                        if !cancel.load(Ordering::Relaxed) {
                                            if let Ok(mut q) = queue.lock() {
                                                q.push(AddMsg::OnlineFailed(e));
                                            }
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            if let Ok(mut q) = queue.lock() {
                                q.push(AddMsg::OnlineFailed(e));
                            }
                        }
                    }
                }
                OnlineKind::Enterprise => {
                    match start_enterprise_login(&start_url, Some(&region), Some(priv_mode)).await {
                        Ok(info) => {
                            if let Ok(mut q) = queue.lock() {
                                q.push(AddMsg::OnlineStarted {
                                    kind,
                                    auth_url: info.authorize_url,
                                    user_code: None,
                                    browser: info.browser,
                                });
                            }
                            crate::events::repaint();
                            while !cancel.load(Ordering::Relaxed) {
                                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                                if cancel.load(Ordering::Relaxed) {
                                    break;
                                }
                                match poll_enterprise_login().await {
                                    Ok(res) if res.completed => {
                                        if let Some(creds) = res.credentials {
                                            if let Ok(mut q) = queue.lock() {
                                                q.push(AddMsg::CredsCompleted(creds));
                                            }
                                        }
                                        break;
                                    }
                                    Ok(_) => {}
                                    Err(e) => {
                                        if !cancel.load(Ordering::Relaxed) {
                                            if let Ok(mut q) = queue.lock() {
                                                q.push(AddMsg::OnlineFailed(e));
                                            }
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            if let Ok(mut q) = queue.lock() {
                                q.push(AddMsg::OnlineFailed(e));
                            }
                        }
                    }
                }
            }
            crate::events::repaint();
        });
    }

    fn verify_and_save_online(&mut self, creds: OnlineLoginCredentials) {
        self.submitting = true;
        self.waiting_status = "授权成功，正在校验并拉取账号信息…".to_string();
        let queue = Arc::clone(&self.msg_queue);
        spawn(async move {
            let input = VerifyCredentialsInput {
                refresh_token: creds.refresh_token.clone(),
                client_id: creds.client_id.clone(),
                client_secret: creds.client_secret.clone(),
                region: Some(creds.region.clone()),
                auth_method: Some(creds.auth_method.clone()),
                provider: Some(creds.provider.clone()),
                profile_arn: creds.profile_arn.clone(),
            };
            let res = match verify_credentials(input).await {
                Ok(snap) => {
                    let updated = upsert_account_from_snapshot(
                        snap,
                        AccountUpsertMeta {
                            password: None,
                            nickname: None,
                            region: Some(creds.region),
                            client_id: creds.client_id,
                            client_secret: creds.client_secret,
                            start_url: creds.start_url,
                            auth_method: Some(creds.auth_method),
                            provider: Some(creds.provider),
                            fallback_refresh: creds.refresh_token,
                        },
                    );
                    Ok(updated)
                }
                Err(e) => Err(e),
            };
            if let Ok(mut q) = queue.lock() {
                q.push(AddMsg::Saved(res));
            }
            crate::events::repaint();
        });
    }

    fn verify_and_save_manual(&mut self) {
        let rt = self.refresh_token.trim().to_string();
        if rt.is_empty() {
            self.error = Some("RefreshToken 不能为空".to_string());
            return;
        }
        let social = is_social_idp(&self.provider);
        if !social && (self.client_id.trim().is_empty() || self.client_secret.trim().is_empty()) {
            self.error = Some("IdC / Builder ID / Enterprise 登录需要填写 ClientId 与 ClientSecret".to_string());
            return;
        }
        self.error = None;
        self.submitting = true;
        let queue = Arc::clone(&self.msg_queue);
        let provider = normalize_idp(Some(&self.provider));
        let auth_method = if is_social_idp(&provider) { "social" } else { "IdC" }.to_string();
        let region = self.region.clone();
        let client_id = (!social && !self.client_id.trim().is_empty()).then(|| self.client_id.trim().to_string());
        let client_secret = (!social && !self.client_secret.trim().is_empty()).then(|| self.client_secret.trim().to_string());
        let nickname = (!self.nickname.trim().is_empty()).then(|| self.nickname.trim().to_string());
        let password = (!self.password.trim().is_empty()).then(|| self.password.trim().to_string());

        spawn(async move {
            let input = VerifyCredentialsInput {
                refresh_token: rt.clone(),
                client_id: client_id.clone(),
                client_secret: client_secret.clone(),
                region: Some(region.clone()),
                auth_method: Some(auth_method.clone()),
                provider: Some(provider.clone()),
                profile_arn: None,
            };
            let res = match verify_credentials(input).await {
                Ok(snap) => Ok(upsert_account_from_snapshot(
                    snap,
                    AccountUpsertMeta {
                        password,
                        nickname,
                        region: Some(region),
                        client_id,
                        client_secret,
                        start_url: None,
                        auth_method: Some(auth_method),
                        provider: Some(provider),
                        fallback_refresh: rt,
                    },
                )),
                Err(e) => Err(e),
            };
            if let Ok(mut q) = queue.lock() {
                q.push(AddMsg::Saved(res));
            }
            crate::events::repaint();
        });
    }

    fn load_local(&mut self) {
        self.step = AddStep::Local;
        self.error = None;
        self.submitting = true;
        let queue = Arc::clone(&self.msg_queue);
        spawn(async move {
            let res = read_local_kiro_credentials().await;
            if let Ok(mut q) = queue.lock() {
                q.push(AddMsg::LocalLoaded(res));
            }
            crate::events::repaint();
        });
    }

    fn on_social_callback(&mut self, code: &str, state: &str) {
        if self.step != AddStep::Waiting {
            return;
        }
        self.waiting_status = "收到浏览器回调，正在交换凭据…".to_string();
        let queue = Arc::clone(&self.msg_queue);
        let code_s = code.to_string();
        let state_s = state.to_string();
        spawn(async move {
            match complete_social_login(&code_s, &state_s).await {
                Ok(creds) => {
                    if let Ok(mut q) = queue.lock() {
                        q.push(AddMsg::CredsCompleted(creds));
                    }
                }
                Err(e) => {
                    if let Ok(mut q) = queue.lock() {
                        q.push(AddMsg::OnlineFailed(e));
                    }
                }
            }
            crate::events::repaint();
        });
    }

    fn poll(&mut self) -> Option<bool> {
        let msgs: Vec<AddMsg> = self.msg_queue.lock().ok().map(|mut q| q.drain(..).collect()).unwrap_or_default();
        let mut close_now = false;
        let mut pending_creds: Option<OnlineLoginCredentials> = None;
        for m in msgs {
            match m {
                AddMsg::OnlineStarted {
                    kind,
                    auth_url,
                    user_code,
                    browser,
                } => {
                    self.waiting_kind = kind;
                    self.waiting_url = auth_url;
                    self.waiting_code = user_code;
                    self.waiting_browser = browser;
                    self.waiting_status = "请在打开的浏览器窗口中完成登录授权…".to_string();
                }
                AddMsg::OnlineFailed(err) => {
                    self.waiting_error = Some(err);
                    self.submitting = false;
                }
                AddMsg::CredsCompleted(creds) => {
                    pending_creds = Some(creds);
                }
                AddMsg::LocalLoaded(res) => {
                    self.submitting = false;
                    match res {
                        Ok(local) => {
                            self.provider = normalize_idp(Some(&local.provider));
                            self.refresh_token = local.refresh_token;
                            self.client_id = local.client_id;
                            self.client_secret = local.client_secret;
                            self.region = local.region;
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
                AddMsg::Saved(res) => {
                    self.submitting = false;
                    match res {
                        Ok((email, updated)) => {
                            toast(
                                "success",
                                if updated {
                                    format!("已更新账号 {email}")
                                } else {
                                    format!("已添加账号 {email}")
                                },
                            );
                            close_now = true;
                        }
                        Err(e) => {
                            self.error = Some(e.clone());
                            self.waiting_error = Some(e);
                        }
                    }
                }
            }
        }
        if let Some(creds) = pending_creds {
            self.verify_and_save_online(creds);
        }
        close_now.then_some(true)
    }

    fn cancel_waiting(&mut self) {
        self.cancel_flag.store(true, Ordering::Relaxed);
        cancel_login();
        self.submitting = false;
    }
}

// ============ 共享并发选择器与辅助函数 ============

fn batch_concurrency_stepper(ui: &mut egui::Ui, p: &ThemePalette, disabled: bool) -> usize {
    let stored = get_settings().batch_concurrency.clamp(1, 20) as u32;
    let mut val = stored;
    let mut next_val: Option<u32> = None;

    ui.add_enabled_ui(!disabled, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(
                RichText::new(tr("components.batchConcurrency", "并发"))
                    .size(12.0)
                    .color(p.text_muted),
            );
            if ant_button(ui, p, "−", BtnKind::Default, BtnSize::Small, None)
                .on_hover_text("1..20")
                .clicked()
                && val > 1
            {
                next_val = Some(val - 1);
            }
            let dv = ui.add_sized(
                Vec2::new(40.0, 22.0),
                egui::DragValue::new(&mut val).range(1..=20).speed(0.1),
            );
            if dv.changed() || dv.lost_focus() {
                let clamped = val.clamp(1, 20);
                if clamped != stored {
                    next_val = Some(clamped);
                }
            }
            if ant_button(ui, p, "+", BtnKind::Default, BtnSize::Small, None)
                .on_hover_text("1..20")
                .clicked()
                && val < 20
            {
                next_val = Some(val + 1);
            }
        });
    });

    if let Some(n) = next_val {
        let clamped = n.clamp(1, 20);
        set_settings(json!({ "batchConcurrency": clamped }));
        return clamped as usize;
    }
    stored as usize
}

fn is_stripe_billing_manage_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.contains("billing.stripe.com")
        || lower.contains("/billing_portal")
        || lower.contains("/p/login")
}

// ============ 2. 批量并发导入共享运行器（文件 / 文本共用） ============

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImportRowState {
    Pending,
    Running,
    Ok,
    Skipped,
    Fail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ImportFilter {
    #[default]
    All,
    Ok,
    Skipped,
    Fail,
}

struct ImportRow {
    index: usize,
    email: String,
    provider: String,
    region: String,
    state: ImportRowState,
    is_update: bool,
    error: Option<String>,
    item: AccountImportItem,
}

enum ImportJobMsg {
    ItemStarted {
        index: usize,
    },
    ItemResult {
        index: usize,
        state: ImportRowState,
        email: Option<String>,
        is_update: bool,
        message: String,
        error: Option<String>,
    },
    Finished,
}

#[derive(Default)]
struct ImportRunner {
    running: bool,
    total: usize,
    done: usize,
    success: usize,
    skipped: usize,
    failed: usize,
    updated: usize,
    filter: ImportFilter,
    rows: Vec<ImportRow>,
    logs: Vec<String>,
    failed_items: Vec<AccountImportItem>,
    cancel: Arc<AtomicBool>,
    queue: Arc<Mutex<Vec<ImportJobMsg>>>,
}

impl ImportRunner {
    fn start(&mut self, items: Vec<AccountImportItem>, concurrency: usize) {
        if items.is_empty() || self.running {
            return;
        }
        self.running = true;
        self.total = items.len();
        self.done = 0;
        self.success = 0;
        self.skipped = 0;
        self.failed = 0;
        self.updated = 0;
        self.filter = ImportFilter::All;
        self.logs.clear();
        self.failed_items.clear();

        let mut seen_tokens: HashSet<String> = HashSet::new();
        let mut to_run: Vec<(usize, AccountImportItem)> = Vec::new();
        self.rows = items
            .into_iter()
            .enumerate()
            .map(|(idx, item)| {
                let provider = normalize_idp(item.provider.as_deref());
                let region = item
                    .region
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| DEFAULT_REGION.to_string());
                let email = item
                    .email
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_default();
                let tok = item.refresh_token.trim().to_string();
                let (state, error) = if tok.is_empty() {
                    self.done += 1;
                    self.skipped += 1;
                    self.logs.push(format!("#{} [跳过] 缺少 RefreshToken", idx + 1));
                    (ImportRowState::Skipped, Some("缺少 RefreshToken".to_string()))
                } else if !seen_tokens.insert(tok) {
                    self.done += 1;
                    self.skipped += 1;
                    self.logs.push(format!("#{} [跳过] 批次内重复凭据", idx + 1));
                    (ImportRowState::Skipped, Some("批次内重复凭据".to_string()))
                } else {
                    to_run.push((idx, item.clone()));
                    (ImportRowState::Pending, None)
                };
                ImportRow {
                    index: idx,
                    email,
                    provider,
                    region,
                    state,
                    is_update: false,
                    error,
                    item,
                }
            })
            .collect();

        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Arc::clone(&cancel);
        let queue = Arc::clone(&self.queue);
        let conc = concurrency.clamp(1, 20);

        if to_run.is_empty() {
            self.running = false;
            toast("warning", format!("已全部跳过（{} 条）", self.skipped));
            return;
        }

        spawn(async move {
            let sem = Arc::new(Semaphore::new(conc));
            let mut handles = Vec::with_capacity(to_run.len());
            for (idx, item) in to_run {
                let permit = sem.clone().acquire_owned().await;
                let cancel_item = Arc::clone(&cancel);
                let q = Arc::clone(&queue);
                handles.push(spawn(async move {
                    let _permit = permit;
                    if cancel_item.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Ok(mut guard) = q.lock() {
                        guard.push(ImportJobMsg::ItemStarted { index: idx });
                    }
                    crate::events::repaint();

                    let idp = normalize_idp(item.provider.as_deref());
                    let auth_method = if is_social_idp(&idp) { "social" } else { "IdC" }.to_string();
                    let region = item
                        .region
                        .clone()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| DEFAULT_REGION.to_string());
                    let input = VerifyCredentialsInput {
                        refresh_token: item.refresh_token.clone(),
                        client_id: item.client_id.clone(),
                        client_secret: item.client_secret.clone(),
                        region: Some(region.clone()),
                        auth_method: Some(auth_method.clone()),
                        provider: Some(idp.clone()),
                        profile_arn: None,
                    };
                    match verify_credentials(input).await {
                        Ok(snap) => {
                            let (email, is_upd) = upsert_account_from_snapshot(
                                snap,
                                AccountUpsertMeta {
                                    password: item.password.clone(),
                                    nickname: item.nickname.clone(),
                                    region: Some(region),
                                    client_id: item.client_id.clone(),
                                    client_secret: item.client_secret.clone(),
                                    start_url: None,
                                    auth_method: Some(auth_method),
                                    provider: Some(idp),
                                    fallback_refresh: item.refresh_token.clone(),
                                },
                            );
                            let label = if is_upd { "更新" } else { "新增" };
                            if let Ok(mut guard) = q.lock() {
                                guard.push(ImportJobMsg::ItemResult {
                                    index: idx,
                                    state: ImportRowState::Ok,
                                    email: Some(email.clone()),
                                    is_update: is_upd,
                                    message: format!("[{label}] {email}"),
                                    error: None,
                                });
                            }
                        }
                        Err(err) => {
                            let hint = item.email.as_deref().unwrap_or("未知邮箱");
                            if let Ok(mut guard) = q.lock() {
                                guard.push(ImportJobMsg::ItemResult {
                                    index: idx,
                                    state: ImportRowState::Fail,
                                    email: None,
                                    is_update: false,
                                    message: format!("[失败] {hint}: {err}"),
                                    error: Some(err),
                                });
                            }
                        }
                    }
                    crate::events::repaint();
                }));
            }
            for h in handles {
                let _ = h.await;
            }
            if let Ok(mut guard) = queue.lock() {
                guard.push(ImportJobMsg::Finished);
            }
            crate::events::repaint();
        });
    }

    fn poll(&mut self) {
        let msgs: Vec<ImportJobMsg> = self
            .queue
            .lock()
            .ok()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        for m in msgs {
            match m {
                ImportJobMsg::ItemStarted { index } => {
                    if let Some(row) = self.rows.get_mut(index) {
                        row.state = ImportRowState::Running;
                    }
                }
                ImportJobMsg::ItemResult {
                    index,
                    state,
                    email,
                    is_update,
                    message,
                    error,
                } => {
                    self.done += 1;
                    match state {
                        ImportRowState::Ok => {
                            self.success += 1;
                            if is_update {
                                self.updated += 1;
                            }
                        }
                        ImportRowState::Skipped => {
                            self.skipped += 1;
                        }
                        ImportRowState::Fail => {
                            self.failed += 1;
                            if let Some(row) = self.rows.get(index) {
                                self.failed_items.push(row.item.clone());
                            }
                        }
                        _ => {}
                    }
                    if let Some(row) = self.rows.get_mut(index) {
                        row.state = state;
                        row.is_update = is_update;
                        if let Some(e) = email {
                            row.email = e;
                        }
                        row.error = error;
                    }
                    self.logs.push(format!("#{} {message}", index + 1));
                    if self.logs.len() > 200 {
                        let extra = self.logs.len() - 200;
                        self.logs.drain(..extra);
                    }
                }
                ImportJobMsg::Finished => {
                    self.running = false;
                    // 将中止后仍停留在 Running 的条目复位为 Pending
                    for r in &mut self.rows {
                        if r.state == ImportRowState::Running {
                            r.state = ImportRowState::Pending;
                        }
                    }
                    toast(
                        if self.failed > 0 { "warning" } else { "success" },
                        format!(
                            "{}：{} {}，{} {}，{} {}",
                            tr("accountIo.importFinished", "导入完成"),
                            tr("common.success", "成功"),
                            self.success,
                            tr("accountIo.skipTag", "跳过"),
                            self.skipped,
                            tr("common.failed", "失败"),
                            self.failed
                        ),
                    );
                }
            }
        }
    }

    fn render_status_ui(&mut self, ui: &mut egui::Ui, p: &ThemePalette) {
        if self.total == 0 {
            return;
        }
        let frac = (self.done as f32 / self.total as f32).clamp(0.0, 1.0);
        ui.add(egui::ProgressBar::new(frac).text(format!(
            "{} {}/{} · {} {} (更新 {}) · {} {} · {} {}",
            if self.running {
                tr("accountIo.rowImporting", "导入中")
            } else {
                tr("accountIo.importFinished", "导入完成")
            },
            self.done,
            self.total,
            tr("common.success", "成功"),
            self.success,
            self.updated,
            tr("accountIo.skipTag", "跳过"),
            self.skipped,
            tr("common.failed", "失败"),
            self.failed
        )));

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
            let all_lbl = format!("{}（{}）", tr("common.all", "全部"), self.total);
            let ok_lbl = format!("{}（{}）", tr("common.success", "成功"), self.success);
            let skip_lbl = format!("{}（{}）", tr("accountIo.skipTag", "跳过"), self.skipped);
            let fail_lbl = format!("{}（{}）", tr("common.failed", "失败"), self.failed);
            if chip_toggle(ui, p, &all_lbl, self.filter == ImportFilter::All).clicked() {
                self.filter = ImportFilter::All;
            }
            if chip_toggle(ui, p, &ok_lbl, self.filter == ImportFilter::Ok).clicked() {
                self.filter = ImportFilter::Ok;
            }
            if chip_toggle(ui, p, &skip_lbl, self.filter == ImportFilter::Skipped).clicked() {
                self.filter = ImportFilter::Skipped;
            }
            if chip_toggle(ui, p, &fail_lbl, self.filter == ImportFilter::Fail).clicked() {
                self.filter = ImportFilter::Fail;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !self.logs.is_empty() && ui.small_button("复制日志").clicked() {
                    let _ = copy_to_clipboard(&self.logs.join("\n"));
                    toast("success", "已复制全部日志");
                }
                if !self.running && !self.failed_items.is_empty() {
                    if ui
                        .small_button(format!("重试失败 ({})", self.failed_items.len()))
                        .clicked()
                    {
                        let retry = std::mem::take(&mut self.failed_items);
                        let conc = get_settings().batch_concurrency.clamp(1, 20) as usize;
                        self.start(retry, conc);
                    }
                    if ui.small_button("导出失败项 JSON").clicked() {
                        let content = build_import_items_json(&self.failed_items);
                        let filename = failed_items_filename(self.failed_items.len());
                        crate::runtime::spawn(async move {
                            match export_to_file(&content, &filename).await {
                                Ok(v) if v.get("saved").and_then(|s| s.as_bool()) == Some(true) => {
                                    toast("success", "已导出失败项 JSON");
                                }
                                Ok(_) => {}
                                Err(e) => toast("error", format!("导出失败: {e}")),
                            }
                        });
                    }
                }
            });
        });

        ui.add_space(6.0);
        let mask_email = {
            let s = get_settings();
            s.privacy_mode && s.account_privacy_fields.iter().any(|f| f == "email")
        };
        let visible: Vec<&ImportRow> = self
            .rows
            .iter()
            .filter(|r| match self.filter {
                ImportFilter::All => true,
                ImportFilter::Ok => r.state == ImportRowState::Ok,
                ImportFilter::Skipped => r.state == ImportRowState::Skipped,
                ImportFilter::Fail => r.state == ImportRowState::Fail,
            })
            .collect();

        if visible.is_empty() {
            ui.label(
                RichText::new(tr("accountIo.importEmpty", "暂无符合条件的条目"))
                    .small()
                    .color(p.text_muted),
            );
            return;
        }

        egui::ScrollArea::vertical()
            .id_salt(Id::NULL.with("import_rows_scroll"))
            .max_height(210.0)
            .show(ui, |ui| {
                for row in visible {
                    Frame::new()
                        .fill(p.bg_card)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("{}", row.index + 1))
                                        .small()
                                        .monospace()
                                        .color(p.text_muted),
                                );
                                ui.vertical(|ui| {
                                    let email_txt = if row.email.is_empty() {
                                        tr("accountIo.noEmail", "未识别邮箱")
                                    } else {
                                        display_email(&row.email, mask_email)
                                    };
                                    ui.label(strong(email_txt, 12.5).color(p.text_primary));
                                    ui.label(
                                        RichText::new(format!("{} · {}", row.provider, row.region))
                                            .size(11.0)
                                            .color(p.text_muted),
                                    );
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    match row.state {
                                        ImportRowState::Pending => {
                                            ui.label(
                                                RichText::new(tr("accountIo.rowWaiting", "等待导入"))
                                                    .small()
                                                    .color(p.text_muted),
                                            );
                                        }
                                        ImportRowState::Running => {
                                            ui.label(
                                                RichText::new(tr("accountIo.rowImporting", "导入中"))
                                                    .small()
                                                    .color(p.primary),
                                            );
                                            ui.spinner();
                                        }
                                        ImportRowState::Ok => {
                                            let lbl = if row.is_update {
                                                "已更新".to_string()
                                            } else {
                                                tr("accountIo.rowImported", "已导入")
                                            };
                                            let _ = ant_tag(ui, p, &lbl, TagColor::Success);
                                        }
                                        ImportRowState::Skipped => {
                                            let tip = row.error.as_deref().unwrap_or("");
                                            let resp = ant_tag(
                                                ui,
                                                p,
                                                &tr("accountIo.rowSkipped", "已跳过"),
                                                TagColor::Warning,
                                            );
                                            if !tip.is_empty() {
                                                resp.on_hover_text(tip);
                                            }
                                        }
                                        ImportRowState::Fail => {
                                            let err_txt = row
                                                .error
                                                .as_deref()
                                                .unwrap_or("失败");
                                            let _ = ant_tag(
                                                ui,
                                                p,
                                                &tr("common.failed", "失败"),
                                                TagColor::Error,
                                            );
                                            ui.label(
                                                RichText::new(err_txt).small().color(p.danger),
                                            )
                                            .on_hover_text(err_txt);
                                        }
                                    }
                                });
                            });
                        });
                    ui.add_space(4.0);
                }
            });
    }
}

struct ParsedFileEntry {
    name: String,
    bytes: u64,
    kind_label: String,
    items: Vec<AccountImportItem>,
    full_accounts: Option<Vec<Account>>,
    full_groups: Vec<AccountGroup>,
    error: Option<String>,
}

struct ImportFileState {
    files: Vec<ParsedFileEntry>,
    runner: ImportRunner,
}

impl Default for ImportFileState {
    fn default() -> Self {
        Self {
            files: Vec::new(),
            runner: ImportRunner::default(),
        }
    }
}

#[derive(Default)]
struct ImportTextState {
    raw: String,
    cached_len: usize,
    cached_hash: u64,
    cached_full_cnt: usize,
    cached_item_cnt: usize,
    cache_valid: bool,
    runner: ImportRunner,
}

impl ImportTextState {
    fn refresh_parse_cache(&mut self, force: bool) {
        use std::hash::{Hash, Hasher};
        let len = self.raw.len();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.raw.hash(&mut h);
        let hash = h.finish();
        if !force && self.cache_valid && self.cached_len == len && self.cached_hash == hash {
            return;
        }
        let parsed = parse_import_content(&self.raw);
        self.cached_full_cnt = parsed.full_accounts.as_ref().map(Vec::len).unwrap_or(0);
        self.cached_item_cnt = parsed.items.len();
        self.cached_len = len;
        self.cached_hash = hash;
        self.cache_valid = true;
    }
}

// ============ 3. 导出弹窗状态 ============

struct ExportModalState {
    account_ids: Vec<String>,
    format: ExportFormat,
    include_credentials: bool,
    split_zip: bool,
    fields: Vec<ExportFieldSelection>,
}

impl ExportModalState {
    fn new(account_ids: Vec<String>) -> Self {
        let s = get_settings();
        Self {
            account_ids,
            format: ExportFormat::from_str_format(&s.account_export_format),
            include_credentials: true,
            split_zip: false,
            fields: normalize_export_fields(Some(&s.account_export_fields)),
        }
    }

    fn persist_prefs(&self) {
        let field_vals: Vec<Value> = self
            .fields
            .iter()
            .filter_map(|f| serde_json::to_value(f).ok())
            .collect();
        set_settings(json!({
            "accountExportFormat": self.format.as_str(),
            "accountExportFields": field_vals,
        }));
    }
}

// ============ 4. 对话测活弹窗状态 ============

enum TestMsg {
    ModelsLoaded(Result<Vec<KiroModelInfo>, String>),
    Finished(Result<ChatTestResult, (String, Option<ChatRawTrace>)>),
}

struct AccountTestState {
    account_id: String,
    models: Vec<KiroModelInfo>,
    loading_models: bool,
    models_error: Option<String>,
    model_search: String,
    selected_model_id: String,
    selected_effort: String,
    prompt: String,
    request_id: String,
    running: bool,
    cancel_token: Option<CancellationToken>,
    stream_output: String,
    result: Option<ChatTestResult>,
    error: Option<String>,
    raw_trace: Option<ChatRawTrace>,
    show_raw_modal: bool,
    raw_show_auth: bool,
    raw_show_all_frames: bool,
    msg_queue: Arc<Mutex<Vec<TestMsg>>>,
}

impl AccountTestState {
    fn new(account_id: String) -> Self {
        let mut st = Self {
            account_id,
            models: Vec::new(),
            loading_models: true,
            models_error: None,
            model_search: String::new(),
            selected_model_id: String::new(),
            selected_effort: String::new(),
            prompt: "Hi, reply in one short sentence.".to_string(),
            request_id: Uuid::new_v4().to_string(),
            running: false,
            cancel_token: None,
            stream_output: String::new(),
            result: None,
            error: None,
            raw_trace: None,
            show_raw_modal: false,
            raw_show_auth: false,
            raw_show_all_frames: false,
            msg_queue: Arc::new(Mutex::new(Vec::new())),
        };
        st.load_models();
        st
    }

    fn load_models(&mut self) {
        self.loading_models = true;
        self.models_error = None;
        let acc_id = self.account_id.clone();
        let queue = Arc::clone(&self.msg_queue);
        spawn(async move {
            let Some(mut acc) = get_account_data().accounts.into_iter().find(|a| a.id == acc_id) else {
                if let Ok(mut q) = queue.lock() {
                    q.push(TestMsg::ModelsLoaded(Err("账号不存在".to_string())));
                }
                return;
            };
            if acc.credentials.expires_at <= now_ms() + 60_000 {
                if let Ok(res) = refresh_account_token(&acc).await {
                    acc.credentials.access_token = res.access_token;
                    acc.credentials.refresh_token = res.refresh_token;
                    acc.credentials.expires_at = now_ms() + res.expires_in * 1000;
                    let mut store = get_account_data();
                    if let Some(a) = store.accounts.iter_mut().find(|a| a.id == acc_id) {
                        a.credentials = acc.credentials.clone();
                    }
                    set_account_data(store);
                }
            }
            let res = list_kiro_models(
                &acc.credentials.access_token,
                acc.profile_arn.as_deref(),
                acc.credentials.region.as_deref(),
                Some(&acc.idp),
                acc.credentials.auth_method.as_deref(),
            )
            .await;
            if let Ok(mut q) = queue.lock() {
                q.push(TestMsg::ModelsLoaded(res));
            }
            crate::events::repaint();
        });
    }

    fn start_test(&mut self) {
        if self.running || self.selected_model_id.is_empty() {
            return;
        }
        self.running = true;
        self.stream_output.clear();
        self.result = None;
        self.error = None;
        self.raw_trace = None;
        let req_id = Uuid::new_v4().to_string();
        self.request_id = req_id.clone();
        let token = CancellationToken::new();
        self.cancel_token = Some(token.clone());

        let acc_id = self.account_id.clone();
        let model_id = self.selected_model_id.clone();
        let prompt = self.prompt.clone();
        let effort = self
            .models
            .iter()
            .find(|m| m.model_id == model_id)
            .and_then(|m| build_model_request_fields(m.effort.as_ref(), Some(&self.selected_effort)));
        let queue = Arc::clone(&self.msg_queue);

        spawn(async move {
            let Some(mut acc) = get_account_data().accounts.into_iter().find(|a| a.id == acc_id) else {
                if let Ok(mut q) = queue.lock() {
                    q.push(TestMsg::Finished(Err(("账号不存在".to_string(), None))));
                }
                return;
            };
            if acc.credentials.expires_at <= now_ms() + 60_000 {
                if let Ok(res) = refresh_account_token(&acc).await {
                    acc.credentials.access_token = res.access_token;
                    acc.credentials.refresh_token = res.refresh_token;
                    acc.credentials.expires_at = now_ms() + res.expires_in * 1000;
                }
            }
            let input = ChatTestInput {
                account_id: acc.id.clone(),
                access_token: acc.credentials.access_token.clone(),
                model_id,
                message: prompt,
                profile_arn: acc.profile_arn.clone(),
                region: acc.credentials.region.clone(),
                idp: Some(acc.idp.clone()),
                auth_method: acc.credentials.auth_method.clone(),
                additional_model_request_fields: effort,
            };
            let req_id_cb = req_id.clone();
            let res = stream_kiro_chat(
                &input,
                move |delta| {
                    crate::events::emit(AppEvent::ChatChunk(crate::types::ChatTestChunk {
                        request_id: req_id_cb.clone(),
                        delta: delta.to_string(),
                    }));
                },
                token,
            )
            .await
            .map_err(|e| (e.message, Some(e.trace)));

            if let Ok(mut q) = queue.lock() {
                q.push(TestMsg::Finished(res));
            }
            crate::events::repaint();
        });
    }

    fn poll(&mut self) {
        let msgs: Vec<TestMsg> = self.msg_queue.lock().ok().map(|mut q| q.drain(..).collect()).unwrap_or_default();
        for m in msgs {
            match m {
                TestMsg::ModelsLoaded(res) => {
                    self.loading_models = false;
                    match res {
                        Ok(list) => {
                            if let Some(first) = list.first() {
                                if self.selected_model_id.is_empty() {
                                    self.selected_model_id = first.model_id.clone();
                                    self.sync_effort_default(first);
                                }
                            }
                            self.models = list;
                        }
                        Err(e) => self.models_error = Some(e),
                    }
                }
                TestMsg::Finished(res) => {
                    self.running = false;
                    self.cancel_token = None;
                    match res {
                        Ok(r) => {
                            if self.stream_output.is_empty() {
                                self.stream_output = r.text.clone();
                            }
                            self.raw_trace = r.raw.clone();
                            self.result = Some(r);
                        }
                        Err((err, trace)) => {
                            self.error = Some(err);
                            self.raw_trace = trace;
                        }
                    }
                }
            }
        }
    }

    fn sync_effort_default(&mut self, model: &KiroModelInfo) {
        if let Some(eff) = &model.effort {
            self.selected_effort = eff
                .default
                .clone()
                .or_else(|| eff.options.first().cloned())
                .unwrap_or_default();
        } else {
            self.selected_effort.clear();
        }
    }
}

// ============ 5. API Key 生成与批量生成 ============

enum ApiKeyMsg {
    Loaded(Result<Vec<AccountApiKeyItem>, String>),
    Created(Result<CreateApiKeyResult, String>),
    Deleted(Result<String, String>),
    GatewayAdded(Result<String, String>),
}

struct CreateApiKeyState {
    account_id: String,
    loading: bool,
    creating: bool,
    label: String,
    items: Vec<AccountApiKeyItem>,
    created_result: Option<CreateApiKeyResult>,
    error: Option<String>,
    // Add-to-gateway inline form
    add_gw_open: bool,
    gw_region: String,
    gw_note: String,
    gw_busy: bool,
    queue: Arc<Mutex<Vec<ApiKeyMsg>>>,
}

impl CreateApiKeyState {
    fn new(account_id: String) -> Self {
        let mut st = Self {
            account_id,
            loading: true,
            creating: false,
            label: format!("kiro-{}", &Uuid::new_v4().to_string()[..6]),
            items: Vec::new(),
            created_result: None,
            error: None,
            add_gw_open: false,
            gw_region: DEFAULT_REGION.to_string(),
            gw_note: String::new(),
            gw_busy: false,
            queue: Arc::new(Mutex::new(Vec::new())),
        };
        st.reload();
        st
    }

    fn reload(&mut self) {
        self.loading = true;
        self.error = None;
        let acc_id = self.account_id.clone();
        let queue = Arc::clone(&self.queue);
        spawn(async move {
            let Some(acc) = get_account_data().accounts.into_iter().find(|a| a.id == acc_id) else {
                if let Ok(mut q) = queue.lock() {
                    q.push(ApiKeyMsg::Loaded(Err("账号不存在".to_string())));
                }
                return;
            };
            let res = list_account_api_keys(&acc).await.map(|l| l.keys);
            if let Ok(mut q) = queue.lock() {
                q.push(ApiKeyMsg::Loaded(res));
            }
            crate::events::repaint();
        });
    }

    fn poll(&mut self) {
        let msgs: Vec<ApiKeyMsg> = self.queue.lock().ok().map(|mut q| q.drain(..).collect()).unwrap_or_default();
        for m in msgs {
            match m {
                ApiKeyMsg::Loaded(res) => {
                    self.loading = false;
                    match res {
                        Ok(list) => self.items = list,
                        Err(e) => self.error = Some(e),
                    }
                }
                ApiKeyMsg::Created(res) => {
                    self.creating = false;
                    match res {
                        Ok(created) => {
                            self.gw_region = created.region.clone();
                            self.created_result = Some(created);
                            self.reload();
                            toast("success", "API Key 创建成功，请及时保存明文");
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
                ApiKeyMsg::Deleted(res) => match res {
                    Ok(kid) => {
                        self.items.retain(|i| i.key_id != kid);
                        toast("success", "已删除远端 API Key");
                    }
                    Err(e) => toast("error", format!("删除失败: {e}")),
                },
                ApiKeyMsg::GatewayAdded(res) => {
                    self.gw_busy = false;
                    match res {
                        Ok(msg) => {
                            self.add_gw_open = false;
                            toast("success", msg);
                        }
                        Err(e) => toast("error", format!("添加失败: {e}")),
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatchItemState {
    Pending,
    Running,
    Ok,
    Fail,
}

struct BatchKeyRow {
    account_id: String,
    email: String,
    state: BatchItemState,
    api_key: String,
    #[allow(dead_code)]
    region: String,
    error: Option<String>,
}

enum BatchKeyMsg {
    Started(usize),
    RowResult {
        idx: usize,
        ok: bool,
        api_key: String,
        region: String,
        error: Option<String>,
    },
    Finished,
    ImportedGateway(Result<String, String>),
}

struct BatchCreateApiKeyState {
    label: String,
    running: bool,
    started: bool,
    done: usize,
    rows: Vec<BatchKeyRow>,
    saved_or_copied: bool,
    confirm_close: bool,
    gw_region: String,
    gw_busy: bool,
    cancel: Arc<AtomicBool>,
    queue: Arc<Mutex<Vec<BatchKeyMsg>>>,
}

impl BatchCreateApiKeyState {
    fn new(account_ids: Vec<String>) -> Self {
        let store = get_account_data();
        let rows = account_ids
            .iter()
            .filter_map(|id| {
                store.accounts.iter().find(|a| &a.id == id).map(|a| BatchKeyRow {
                    account_id: a.id.clone(),
                    email: a.email.clone(),
                    state: BatchItemState::Pending,
                    api_key: String::new(),
                    region: String::new(),
                    error: None,
                })
            })
            .collect();
        Self {
            label: format!("batch-{}", &Uuid::new_v4().to_string()[..6]),
            running: false,
            started: false,
            done: 0,
            rows,
            saved_or_copied: false,
            confirm_close: false,
            gw_region: DEFAULT_REGION.to_string(),
            gw_busy: false,
            cancel: Arc::new(AtomicBool::new(false)),
            queue: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn start(&mut self, retry_failed_only: bool) {
        if self.running || self.label.trim().is_empty() {
            return;
        }
        let mut to_run: Vec<(usize, String)> = Vec::new();
        for (idx, r) in self.rows.iter_mut().enumerate() {
            if retry_failed_only {
                if r.state == BatchItemState::Fail || r.state == BatchItemState::Pending {
                    r.state = BatchItemState::Pending;
                    r.error = None;
                    to_run.push((idx, r.account_id.clone()));
                }
            } else {
                r.state = BatchItemState::Pending;
                r.api_key.clear();
                r.error = None;
                to_run.push((idx, r.account_id.clone()));
            }
        }
        if to_run.is_empty() {
            return;
        }
        self.running = true;
        self.started = true;
        self.done = self
            .rows
            .iter()
            .filter(|r| matches!(r.state, BatchItemState::Ok | BatchItemState::Fail))
            .count();
        if !retry_failed_only {
            self.saved_or_copied = false;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Arc::clone(&cancel);
        let label = self.label.trim().to_string();
        let queue = Arc::clone(&self.queue);
        let conc = get_settings().batch_concurrency.clamp(1, 20) as usize;
        spawn(async move {
            let store = get_account_data();
            let sem = Arc::new(Semaphore::new(conc));
            let mut handles = Vec::with_capacity(to_run.len());
            for (idx, id) in to_run {
                let Some(acc) = store.accounts.iter().find(|a| a.id == id).cloned() else {
                    continue;
                };
                let permit = sem.clone().acquire_owned().await;
                let cancel_item = Arc::clone(&cancel);
                let q = Arc::clone(&queue);
                let lbl = label.clone();
                handles.push(spawn(async move {
                    let _permit = permit;
                    if cancel_item.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Ok(mut guard) = q.lock() {
                        guard.push(BatchKeyMsg::Started(idx));
                    }
                    crate::events::repaint();

                    let msg = match create_account_api_key(&acc, &lbl).await {
                        Ok(res) => BatchKeyMsg::RowResult {
                            idx,
                            ok: true,
                            api_key: res.api_key,
                            region: res.region,
                            error: None,
                        },
                        Err(e) => BatchKeyMsg::RowResult {
                            idx,
                            ok: false,
                            api_key: String::new(),
                            region: String::new(),
                            error: Some(e),
                        },
                    };
                    if let Ok(mut guard) = q.lock() {
                        guard.push(msg);
                    }
                    crate::events::repaint();
                }));
            }
            for h in handles {
                let _ = h.await;
            }
            if let Ok(mut q) = queue.lock() {
                q.push(BatchKeyMsg::Finished);
            }
            crate::events::repaint();
        });
    }

    fn poll(&mut self) {
        let msgs: Vec<BatchKeyMsg> = self
            .queue
            .lock()
            .ok()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        for m in msgs {
            match m {
                BatchKeyMsg::Started(idx) => {
                    if let Some(r) = self.rows.get_mut(idx) {
                        r.state = BatchItemState::Running;
                    }
                }
                BatchKeyMsg::RowResult {
                    idx,
                    ok,
                    api_key,
                    region,
                    error,
                } => {
                    if let Some(r) = self.rows.get_mut(idx) {
                        r.state = if ok {
                            BatchItemState::Ok
                        } else {
                            BatchItemState::Fail
                        };
                        r.api_key = api_key;
                        r.region = region;
                        r.error = error;
                    }
                    self.done = self
                        .rows
                        .iter()
                        .filter(|r| matches!(r.state, BatchItemState::Ok | BatchItemState::Fail))
                        .count();
                }
                BatchKeyMsg::Finished => {
                    self.running = false;
                    for r in &mut self.rows {
                        if r.state == BatchItemState::Running {
                            r.state = BatchItemState::Pending;
                        }
                    }
                }
                BatchKeyMsg::ImportedGateway(res) => {
                    self.gw_busy = false;
                    match res {
                        Ok(msg) => {
                            self.saved_or_copied = true;
                            toast("success", msg);
                        }
                        Err(e) => toast("error", e),
                    }
                }
            }
        }
    }
}

// ============ 6. 订阅与批量订阅链接 ============

enum SubMsg {
    EntryLoaded(Result<SubscriptionEntry, String>),
    ManageOpened(Result<(), String>),
    CheckoutCreated(Result<String, String>),
}

struct SubscriptionState {
    account_id: String,
    loading: bool,
    creating: bool,
    entry: Option<SubscriptionEntry>,
    checkout_url: Option<String>,
    error: Option<String>,
    close_on_manage: bool,
    queue: Arc<Mutex<Vec<SubMsg>>>,
}

impl SubscriptionState {
    fn new(account_id: String) -> Self {
        let mut st = Self {
            account_id,
            loading: true,
            creating: false,
            entry: None,
            checkout_url: None,
            error: None,
            close_on_manage: false,
            queue: Arc::new(Mutex::new(Vec::new())),
        };
        st.load();
        st
    }

    fn load(&mut self) {
        self.loading = true;
        self.error = None;
        let acc_id = self.account_id.clone();
        let queue = Arc::clone(&self.queue);
        spawn(async move {
            let Some(mut acc) = get_account_data().accounts.into_iter().find(|a| a.id == acc_id) else {
                if let Ok(mut q) = queue.lock() {
                    q.push(SubMsg::EntryLoaded(Err("账号不存在".to_string())));
                }
                return;
            };
            if let Ok(snap) = check_account_status(&acc).await {
                let mut store = get_account_data();
                if let Some(a) = store.accounts.iter_mut().find(|a| a.id == acc_id) {
                    apply_snapshot_to_account(a, &snap);
                    acc = a.clone();
                }
                set_account_data(store);
            }
            match get_subscription_entry(&acc).await {
                Ok(entry) => {
                    if let Some(url) = entry.manage_url.clone() {
                        let res = open_in_app_url(&url, Some("管理订阅")).await.map(|_| ());
                        if let Ok(mut q) = queue.lock() {
                            q.push(SubMsg::ManageOpened(res));
                        }
                    } else if let Ok(mut q) = queue.lock() {
                        q.push(SubMsg::EntryLoaded(Ok(entry)));
                    }
                }
                Err(e) => {
                    if let Ok(mut q) = queue.lock() {
                        q.push(SubMsg::EntryLoaded(Err(e)));
                    }
                }
            }
            crate::events::repaint();
        });
    }

    fn poll(&mut self) {
        let msgs: Vec<SubMsg> = self.queue.lock().ok().map(|mut q| q.drain(..).collect()).unwrap_or_default();
        for m in msgs {
            match m {
                SubMsg::EntryLoaded(res) => {
                    self.loading = false;
                    match res {
                        Ok(e) => self.entry = Some(e),
                        Err(e) => self.error = Some(e),
                    }
                }
                SubMsg::ManageOpened(res) => {
                    self.loading = false;
                    match res {
                        Ok(()) => {
                            toast("success", "已在应用内打开订阅管理页面");
                            self.close_on_manage = true;
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
                SubMsg::CheckoutCreated(res) => {
                    self.creating = false;
                    match res {
                        Ok(url) => {
                            self.checkout_url = Some(url.clone());
                            spawn(async move {
                                let _ = open_url(&url, None).await;
                            });
                            toast("success", "已生成结账链接并在浏览器打开");
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
            }
        }
    }
}

#[derive(Clone)]
struct PlanTierResult {
    url: Option<String>,
    error: Option<String>,
}

struct BatchSubRow {
    account_id: String,
    email: String,
    subscription: Option<String>,
    state: BatchItemState,
    url: String,
    error: Option<String>,
}

enum BatchSubMsg {
    Plans(Result<Vec<SubscriptionPlan>, String>),
    Started {
        idx: usize,
        plan_type: String,
    },
    RowResult {
        idx: usize,
        plan_type: String,
        ok: bool,
        url: String,
        error: Option<String>,
    },
    Finished,
}

struct BatchSubscriptionState {
    account_ids: Vec<String>,
    loading_plans: bool,
    plans: Vec<SubscriptionPlan>,
    selected_plan_type: String,
    running: bool,
    started: bool,
    aborted: bool,
    done: usize,
    rows: Vec<BatchSubRow>,
    /// 各档位独立缓存的结果：plan_type -> (account_id -> PlanTierResult)
    results_by_plan: HashMap<String, HashMap<String, PlanTierResult>>,
    copy_picker_open: bool,
    copy_email: bool,
    copy_url: bool,
    error: Option<String>,
    cancel: Arc<AtomicBool>,
    queue: Arc<Mutex<Vec<BatchSubMsg>>>,
}

impl BatchSubscriptionState {
    fn new(account_ids: Vec<String>) -> Self {
        let store = get_account_data();
        let rows = account_ids
            .iter()
            .filter_map(|id| {
                store.accounts.iter().find(|a| &a.id == id).map(|a| BatchSubRow {
                    account_id: a.id.clone(),
                    email: a.email.clone(),
                    subscription: if a.subscription.sub_type.is_empty() {
                        None
                    } else {
                        Some(a.subscription.sub_type.clone())
                    },
                    state: BatchItemState::Pending,
                    url: String::new(),
                    error: None,
                })
            })
            .collect();
        let mut st = Self {
            account_ids,
            loading_plans: true,
            plans: Vec::new(),
            selected_plan_type: String::new(),
            running: false,
            started: false,
            aborted: false,
            done: 0,
            rows,
            results_by_plan: HashMap::new(),
            copy_picker_open: false,
            copy_email: true,
            copy_url: true,
            error: None,
            cancel: Arc::new(AtomicBool::new(false)),
            queue: Arc::new(Mutex::new(Vec::new())),
        };
        st.load_plans();
        st
    }

    fn apply_plan_results(&mut self) {
        let plan_map = self.results_by_plan.get(&self.selected_plan_type);
        let mut done = 0usize;
        for r in &mut self.rows {
            if let Some(res) = plan_map.and_then(|m| m.get(&r.account_id)) {
                if let Some(url) = &res.url {
                    r.state = BatchItemState::Ok;
                    r.url = url.clone();
                    r.error = None;
                    done += 1;
                } else {
                    r.state = BatchItemState::Fail;
                    r.url.clear();
                    r.error = res.error.clone();
                    done += 1;
                }
            } else {
                r.state = BatchItemState::Pending;
                r.url.clear();
                r.error = None;
            }
        }
        self.done = done;
    }

    fn load_plans(&mut self) {
        self.loading_plans = true;
        self.error = None;
        let first_id = self.account_ids.first().cloned();
        let queue = Arc::clone(&self.queue);
        spawn(async move {
            let Some(id) = first_id else {
                if let Ok(mut q) = queue.lock() {
                    q.push(BatchSubMsg::Plans(Err(tr("accountForms.batchSubNoAccount", "没有选中的账号"))));
                }
                crate::events::repaint();
                return;
            };
            let Some(acc) = get_account_data().accounts.into_iter().find(|a| a.id == id) else {
                if let Ok(mut q) = queue.lock() {
                    q.push(BatchSubMsg::Plans(Err("账号不存在".to_string())));
                }
                crate::events::repaint();
                return;
            };
            let res = list_subscription_plans(&acc).await;
            if let Ok(mut q) = queue.lock() {
                q.push(BatchSubMsg::Plans(res));
            }
            crate::events::repaint();
        });
    }

    fn start(&mut self, retry_failed_only: bool) {
        if self.running || self.selected_plan_type.is_empty() {
            return;
        }
        let sub_type = self.selected_plan_type.clone();
        let mut to_run: Vec<(usize, String)> = Vec::new();
        for (idx, r) in self.rows.iter_mut().enumerate() {
            if retry_failed_only {
                if matches!(r.state, BatchItemState::Fail | BatchItemState::Pending) {
                    r.state = BatchItemState::Pending;
                    r.error = None;
                    to_run.push((idx, r.account_id.clone()));
                }
            } else if r.state != BatchItemState::Ok {
                r.state = BatchItemState::Pending;
                r.url.clear();
                r.error = None;
                to_run.push((idx, r.account_id.clone()));
            }
        }
        if to_run.is_empty() {
            return;
        }
        self.running = true;
        self.started = true;
        self.aborted = false;
        self.done = self
            .rows
            .iter()
            .filter(|r| matches!(r.state, BatchItemState::Ok | BatchItemState::Fail))
            .count();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Arc::clone(&cancel);
        let queue = Arc::clone(&self.queue);
        let conc = get_settings().batch_concurrency.clamp(1, 20) as usize;
        spawn(async move {
            let store = get_account_data();
            let sem = Arc::new(Semaphore::new(conc));
            let mut handles = Vec::with_capacity(to_run.len());
            for (idx, id) in to_run {
                let Some(acc) = store.accounts.iter().find(|a| a.id == id).cloned() else {
                    continue;
                };
                let permit = sem.clone().acquire_owned().await;
                let cancel_item = Arc::clone(&cancel);
                let q = Arc::clone(&queue);
                let plan = sub_type.clone();
                handles.push(spawn(async move {
                    let _permit = permit;
                    if cancel_item.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Ok(mut guard) = q.lock() {
                        guard.push(BatchSubMsg::Started {
                            idx,
                            plan_type: plan.clone(),
                        });
                    }
                    crate::events::repaint();

                    let msg = match create_subscription_checkout(&acc, &plan, true).await {
                        Ok(c) if !c.url.trim().is_empty() => {
                            if is_stripe_billing_manage_url(&c.url) {
                                BatchSubMsg::RowResult {
                                    idx,
                                    plan_type: plan,
                                    ok: false,
                                    url: String::new(),
                                    error: Some("已忽略 Stripe 账单管理链接（非 checkout 结账链接）".to_string()),
                                }
                            } else {
                                BatchSubMsg::RowResult {
                                    idx,
                                    plan_type: plan,
                                    ok: true,
                                    url: c.url,
                                    error: None,
                                }
                            }
                        }
                        Ok(_) => BatchSubMsg::RowResult {
                            idx,
                            plan_type: plan,
                            ok: false,
                            url: String::new(),
                            error: Some(tr("accountForms.batchSubGenerateFailed", "生成订阅链接失败")),
                        },
                        Err(e) => BatchSubMsg::RowResult {
                            idx,
                            plan_type: plan,
                            ok: false,
                            url: String::new(),
                            error: Some(e),
                        },
                    };
                    if let Ok(mut guard) = q.lock() {
                        guard.push(msg);
                    }
                    crate::events::repaint();
                }));
            }
            for h in handles {
                let _ = h.await;
            }
            if let Ok(mut q) = queue.lock() {
                q.push(BatchSubMsg::Finished);
            }
            crate::events::repaint();
        });
    }

    fn checkout_rows(&self) -> Vec<&BatchSubRow> {
        self.rows
            .iter()
            .filter(|r| {
                r.state == BatchItemState::Ok
                    && !r.url.trim().is_empty()
                    && !is_stripe_billing_manage_url(&r.url)
            })
            .collect()
    }

    fn selected_plan_title(&self) -> &str {
        self.plans
            .iter()
            .find(|p| p.subscription_type == self.selected_plan_type)
            .map(|p| p.title.as_str())
            .unwrap_or(&self.selected_plan_type)
    }

    fn poll(&mut self) {
        let msgs: Vec<BatchSubMsg> = self
            .queue
            .lock()
            .ok()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        for m in msgs {
            match m {
                BatchSubMsg::Plans(res) => {
                    self.loading_plans = false;
                    match res {
                        Ok(p) => {
                            // 对齐上游：免费档没有结算链接，不列出
                            let paid: Vec<SubscriptionPlan> =
                                p.into_iter().filter(|pl| pl.amount > 0.0).collect();
                            if paid.is_empty() {
                                self.error = Some(tr("accountForms.noPlansReturned", "未返回可开通的付费订阅档位"));
                            } else {
                                self.selected_plan_type = paid[0].subscription_type.clone();
                            }
                            self.plans = paid;
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
                BatchSubMsg::Started { idx, plan_type } => {
                    if plan_type == self.selected_plan_type {
                        if let Some(r) = self.rows.get_mut(idx) {
                            r.state = BatchItemState::Running;
                        }
                    }
                }
                BatchSubMsg::RowResult {
                    idx,
                    plan_type,
                    ok,
                    url,
                    error,
                } => {
                    if let Some(r) = self.rows.get_mut(idx) {
                        let tier_entry = PlanTierResult {
                            url: ok.then(|| url.clone()),
                            error: error.clone(),
                        };
                        self.results_by_plan
                            .entry(plan_type.clone())
                            .or_default()
                            .insert(r.account_id.clone(), tier_entry);
                        if plan_type == self.selected_plan_type {
                            r.state = if ok {
                                BatchItemState::Ok
                            } else {
                                BatchItemState::Fail
                            };
                            r.url = url;
                            r.error = error;
                        }
                    }
                    self.done = self
                        .rows
                        .iter()
                        .filter(|r| matches!(r.state, BatchItemState::Ok | BatchItemState::Fail))
                        .count();
                }
                BatchSubMsg::Finished => {
                    self.running = false;
                    self.aborted = false;
                    for r in &mut self.rows {
                        if r.state == BatchItemState::Running {
                            r.state = BatchItemState::Pending;
                        }
                    }
                }
            }
        }
    }
}

// ============ 7. 用量趋势弹窗 ============

struct UsageHistoryState {
    account_id: String,
    entries: Vec<UsageHistoryEntry>,
    refreshing: bool,
    confirm_clear: bool,
    done_flag: Arc<Mutex<Option<Result<(), String>>>>,
}

impl UsageHistoryState {
    fn new(account_id: String) -> Self {
        let entries = get_usage_history(&account_id);
        Self {
            account_id,
            entries,
            refreshing: false,
            confirm_clear: false,
            done_flag: Arc::new(Mutex::new(None)),
        }
    }

    fn refresh_now(&mut self) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        let acc_id = self.account_id.clone();
        let flag = Arc::clone(&self.done_flag);
        spawn(async move {
            let Some(acc) = get_account_data().accounts.into_iter().find(|a| a.id == acc_id) else {
                if let Ok(mut f) = flag.lock() {
                    *f = Some(Err("账号不存在".to_string()));
                }
                return;
            };
            let res = match check_account_status(&acc).await {
                Ok(snap) => {
                    let mut store = get_account_data();
                    if let Some(a) = store.accounts.iter_mut().find(|a| a.id == acc_id) {
                        apply_snapshot_to_account(a, &snap);
                        append_usage_point(&a.id, &a.usage);
                    }
                    set_account_data(store);
                    Ok(())
                }
                Err(err) => Err(err.message),
            };
            if let Ok(mut f) = flag.lock() {
                *f = Some(res);
            }
            crate::events::repaint();
        });
    }

    fn poll(&mut self) {
        if let Some(res) = self.done_flag.lock().ok().and_then(|mut f| f.take()) {
            self.refreshing = false;
            self.entries = get_usage_history(&self.account_id);
            match res {
                Ok(()) => toast("success", "已刷新用量并记录历史点"),
                Err(e) => toast("error", format!("刷新失败: {e}")),
            }
        }
    }
}

// ============ 8. 模型列表与批量获取模型 ============

struct ModelListState {
    account_id: String,
    loading: bool,
    models: Vec<KiroModelInfo>,
    error: Option<String>,
    result_slot: Arc<Mutex<Option<Result<Vec<KiroModelInfo>, String>>>>,
}

impl ModelListState {
    fn new(account_id: String) -> Self {
        let mut st = Self {
            account_id,
            loading: true,
            models: Vec::new(),
            error: None,
            result_slot: Arc::new(Mutex::new(None)),
        };
        st.load();
        st
    }

    fn load(&mut self) {
        self.loading = true;
        self.error = None;
        let acc_id = self.account_id.clone();
        let slot = Arc::clone(&self.result_slot);
        spawn(async move {
            let Some(mut acc) = get_account_data().accounts.into_iter().find(|a| a.id == acc_id) else {
                if let Ok(mut s) = slot.lock() {
                    *s = Some(Err("账号不存在".to_string()));
                }
                return;
            };
            if acc.credentials.expires_at <= now_ms() + 60_000 {
                if let Ok(res) = refresh_account_token(&acc).await {
                    acc.credentials.access_token = res.access_token;
                    acc.credentials.refresh_token = res.refresh_token;
                    acc.credentials.expires_at = now_ms() + res.expires_in * 1000;
                }
            }
            let res = list_kiro_models(
                &acc.credentials.access_token,
                acc.profile_arn.as_deref(),
                acc.credentials.region.as_deref(),
                Some(&acc.idp),
                acc.credentials.auth_method.as_deref(),
            )
            .await;
            if let Ok(mut s) = slot.lock() {
                *s = Some(res);
            }
            crate::events::repaint();
        });
    }

    fn poll(&mut self) {
        if let Some(res) = self.result_slot.lock().ok().and_then(|mut s| s.take()) {
            self.loading = false;
            match res {
                Ok(list) => self.models = list,
                Err(e) => self.error = Some(e),
            }
        }
    }
}

struct BatchModelsRow {
    account_id: String,
    email: String,
    state: BatchItemState,
    models: Vec<String>,
    error: Option<String>,
}

enum BatchModelsMsg {
    Started(usize),
    RowResult {
        idx: usize,
        ok: bool,
        models: Vec<String>,
        error: Option<String>,
    },
    Finished,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BatchModelFilter {
    All,
    Success,
    Failed,
    Count(usize),
}

struct BatchModelsState {
    running: bool,
    started: bool,
    done: usize,
    rows: Vec<BatchModelsRow>,
    filter: BatchModelFilter,
    cancel: Arc<AtomicBool>,
    queue: Arc<Mutex<Vec<BatchModelsMsg>>>,
}

impl BatchModelsState {
    fn new(account_ids: Vec<String>) -> Self {
        let store = get_account_data();
        let rows = account_ids
            .iter()
            .filter_map(|id| {
                store.accounts.iter().find(|a| &a.id == id).map(|a| BatchModelsRow {
                    account_id: a.id.clone(),
                    email: a.email.clone(),
                    state: BatchItemState::Pending,
                    models: Vec::new(),
                    error: None,
                })
            })
            .collect();
        let mut st = Self {
            running: false,
            started: false,
            done: 0,
            rows,
            filter: BatchModelFilter::All,
            cancel: Arc::new(AtomicBool::new(false)),
            queue: Arc::new(Mutex::new(Vec::new())),
        };
        st.start(false);
        st
    }

    fn start(&mut self, retry_failed_only: bool) {
        if self.running {
            return;
        }
        let mut to_run: Vec<(usize, String)> = Vec::new();
        for (idx, r) in self.rows.iter_mut().enumerate() {
            if retry_failed_only {
                if matches!(r.state, BatchItemState::Fail | BatchItemState::Pending) {
                    r.state = BatchItemState::Pending;
                    r.error = None;
                    to_run.push((idx, r.account_id.clone()));
                }
            } else {
                r.state = BatchItemState::Pending;
                r.models.clear();
                r.error = None;
                to_run.push((idx, r.account_id.clone()));
            }
        }
        if to_run.is_empty() {
            return;
        }
        self.running = true;
        self.started = true;
        self.done = self
            .rows
            .iter()
            .filter(|r| matches!(r.state, BatchItemState::Ok | BatchItemState::Fail))
            .count();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Arc::clone(&cancel);
        let queue = Arc::clone(&self.queue);
        let conc = get_settings().batch_concurrency.clamp(1, 20) as usize;
        spawn(async move {
            let store = get_account_data();
            let sem = Arc::new(Semaphore::new(conc));
            let mut handles = Vec::with_capacity(to_run.len());
            for (idx, id) in to_run {
                let Some(mut acc) = store.accounts.iter().find(|a| a.id == id).cloned() else {
                    continue;
                };
                let permit = sem.clone().acquire_owned().await;
                let cancel_item = Arc::clone(&cancel);
                let q = Arc::clone(&queue);
                handles.push(spawn(async move {
                    let _permit = permit;
                    if cancel_item.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Ok(mut guard) = q.lock() {
                        guard.push(BatchModelsMsg::Started(idx));
                    }
                    crate::events::repaint();

                    if acc.credentials.expires_at <= now_ms() + 60_000 {
                        if let Ok(res) = refresh_account_token(&acc).await {
                            acc.credentials.access_token = res.access_token;
                            acc.credentials.refresh_token = res.refresh_token;
                            acc.credentials.expires_at = now_ms() + res.expires_in * 1000;
                        }
                    }
                    let msg = match list_kiro_models(
                        &acc.credentials.access_token,
                        acc.profile_arn.as_deref(),
                        acc.credentials.region.as_deref(),
                        Some(&acc.idp),
                        acc.credentials.auth_method.as_deref(),
                    )
                    .await
                    {
                        Ok(list) => BatchModelsMsg::RowResult {
                            idx,
                            ok: true,
                            models: list.into_iter().map(|m| m.model_id).collect(),
                            error: None,
                        },
                        Err(e) => BatchModelsMsg::RowResult {
                            idx,
                            ok: false,
                            models: Vec::new(),
                            error: Some(e),
                        },
                    };
                    if let Ok(mut guard) = q.lock() {
                        guard.push(msg);
                    }
                    crate::events::repaint();
                }));
            }
            for h in handles {
                let _ = h.await;
            }
            if let Ok(mut q) = queue.lock() {
                q.push(BatchModelsMsg::Finished);
            }
            crate::events::repaint();
        });
    }

    fn poll(&mut self) {
        let msgs: Vec<BatchModelsMsg> = self
            .queue
            .lock()
            .ok()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        for m in msgs {
            match m {
                BatchModelsMsg::Started(idx) => {
                    if let Some(r) = self.rows.get_mut(idx) {
                        r.state = BatchItemState::Running;
                    }
                }
                BatchModelsMsg::RowResult {
                    idx,
                    ok,
                    models,
                    error,
                } => {
                    if let Some(r) = self.rows.get_mut(idx) {
                        r.state = if ok {
                            BatchItemState::Ok
                        } else {
                            BatchItemState::Fail
                        };
                        r.models = models;
                        r.error = error;
                    }
                    self.done = self
                        .rows
                        .iter()
                        .filter(|r| matches!(r.state, BatchItemState::Ok | BatchItemState::Fail))
                        .count();
                }
                BatchModelsMsg::Finished => {
                    self.running = false;
                    for r in &mut self.rows {
                        if r.state == BatchItemState::Running {
                            r.state = BatchItemState::Pending;
                        }
                    }
                }
            }
        }
    }
}

// ============ 9. 编辑 / 分组 / 批量备注 / 批量查询 ============

struct EditModalState {
    account_id: String,
    nickname: String,
    password: String,
    note: String,
    refresh_token: String,
    client_id: String,
    client_secret: String,
    region: String,
    error: Option<String>,
}

impl EditModalState {
    fn from_account(acc: &Account) -> Self {
        Self {
            account_id: acc.id.clone(),
            nickname: acc.nickname.clone().unwrap_or_default(),
            password: acc.password.clone().unwrap_or_default(),
            note: acc.note.clone().unwrap_or_default(),
            refresh_token: acc.credentials.refresh_token.clone(),
            client_id: acc.credentials.client_id.clone().unwrap_or_default(),
            client_secret: acc.credentials.client_secret.clone().unwrap_or_default(),
            region: acc
                .credentials
                .region
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| DEFAULT_REGION.to_string()),
            error: None,
        }
    }
}

struct GroupManageState {
    new_name: String,
    renaming_id: Option<String>,
    rename_buf: String,
    selected_ids: HashSet<String>,
}

impl Default for GroupManageState {
    fn default() -> Self {
        Self {
            new_name: String::new(),
            renaming_id: None,
            rename_buf: String::new(),
            selected_ids: HashSet::new(),
        }
    }
}

struct GroupPickerState {
    account_ids: Vec<String>,
    selected_groups: HashSet<String>,
}

impl GroupPickerState {
    fn new(account_ids: Vec<String>) -> Self {
        let store = get_account_data();
        let mut common = HashSet::new();
        if let Some(first_id) = account_ids.first() {
            if let Some(acc) = store.accounts.iter().find(|a| a.id == *first_id) {
                for gid in group_ids_of_account(acc) {
                    common.insert(gid);
                }
            }
        }
        Self {
            account_ids,
            selected_groups: common,
        }
    }
}

// ============ AccountModalsState 总调度 ============

enum ActiveAccountModal {
    Add(AddModalState),
    Edit(EditModalState),
    ImportFile(ImportFileState),
    ImportText(ImportTextState),
    Export(ExportModalState),
    Test(AccountTestState),
    CreateApiKey(CreateApiKeyState),
    BatchCreateApiKey(BatchCreateApiKeyState),
    Subscription(SubscriptionState),
    BatchSubscription(BatchSubscriptionState),
    UsageHistory(UsageHistoryState),
    BatchModels(BatchModelsState),
    BatchNote { account_ids: Vec<String>, note: String },
    BatchQuery { text: String },
    GroupManage(GroupManageState),
    GroupPicker(GroupPickerState),
    ModelList(ModelListState),
}

#[derive(Default)]
pub struct AccountModalsState {
    active: Option<ActiveAccountModal>,
}

impl AccountModalsState {
    pub fn open(&mut self, req: AccountModalRequest) {
        match req {
            AccountModalRequest::Add => {
                self.active = Some(ActiveAccountModal::Add(AddModalState::new()));
            }
            AccountModalRequest::Edit(id) => {
                let store = get_account_data();
                if let Some(acc) = store.accounts.iter().find(|a| a.id == id) {
                    self.active = Some(ActiveAccountModal::Edit(EditModalState::from_account(acc)));
                } else {
                    toast("error", "未找到该账号");
                }
            }
            AccountModalRequest::ImportFile => {
                self.active = Some(ActiveAccountModal::ImportFile(ImportFileState::default()));
            }
            AccountModalRequest::ImportText => {
                self.active = Some(ActiveAccountModal::ImportText(ImportTextState::default()));
            }
            AccountModalRequest::Export(ids) => {
                self.active = Some(ActiveAccountModal::Export(ExportModalState::new(ids)));
            }
            AccountModalRequest::Test(id) => {
                self.active = Some(ActiveAccountModal::Test(AccountTestState::new(id)));
            }
            AccountModalRequest::CreateApiKey(id) => {
                self.active = Some(ActiveAccountModal::CreateApiKey(CreateApiKeyState::new(id)));
            }
            AccountModalRequest::BatchCreateApiKey(ids) => {
                self.active = Some(ActiveAccountModal::BatchCreateApiKey(
                    BatchCreateApiKeyState::new(ids),
                ));
            }
            AccountModalRequest::Subscription(id) => {
                self.active = Some(ActiveAccountModal::Subscription(SubscriptionState::new(id)));
            }
            AccountModalRequest::BatchSubscription(ids) => {
                self.active = Some(ActiveAccountModal::BatchSubscription(
                    BatchSubscriptionState::new(ids),
                ));
            }
            AccountModalRequest::UsageHistory(id) => {
                self.active = Some(ActiveAccountModal::UsageHistory(UsageHistoryState::new(id)));
            }
            AccountModalRequest::BatchModels(ids) => {
                self.active = Some(ActiveAccountModal::BatchModels(BatchModelsState::new(ids)));
            }
            AccountModalRequest::BatchNote(ids) => {
                self.active = Some(ActiveAccountModal::BatchNote {
                    account_ids: ids,
                    note: String::new(),
                });
            }
            AccountModalRequest::BatchQuery(queries) => {
                self.active = Some(ActiveAccountModal::BatchQuery {
                    text: queries.join("\n"),
                });
            }
            AccountModalRequest::GroupManage => {
                self.active = Some(ActiveAccountModal::GroupManage(GroupManageState::default()));
            }
            AccountModalRequest::GroupPicker(ids) => {
                self.active = Some(ActiveAccountModal::GroupPicker(GroupPickerState::new(ids)));
            }
            AccountModalRequest::ModelList(id) => {
                self.active = Some(ActiveAccountModal::ModelList(ModelListState::new(id)));
            }
            AccountModalRequest::KiroToolsCheck => {
                request_open_kiro_tools_check(None, KiroToolsMode::Cli);
            }
        }
    }

    pub fn on_event(&mut self, event: &AppEvent) {
        match event {
            AppEvent::SocialCallback(payload) => {
                if let Some(ActiveAccountModal::Add(st)) = &mut self.active {
                    if let Some(err) = &payload.error {
                        st.waiting_error = Some(format!("浏览器授权失败: {err}"));
                    } else if let (Some(code), Some(state)) = (&payload.code, &payload.state) {
                        st.on_social_callback(code, state);
                    }
                }
            }
            AppEvent::ChatChunk(chunk) => {
                if let Some(ActiveAccountModal::Test(st)) = &mut self.active {
                    if st.running && st.request_id == chunk.request_id {
                        st.stream_output.push_str(&chunk.delta);
                    }
                }
            }
            _ => {}
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        let Some(mut modal) = self.active.take() else {
            return;
        };
        let mut open = true;
        let mut switch_to: Option<AccountModalRequest> = None;
        let p = shared.palette;

        match &mut modal {
            ActiveAccountModal::Add(st) => {
                if st.poll() == Some(true) {
                    open = false;
                } else {
                    let w = if matches!(st.step, AddStep::Oidc | AddStep::Local) {
                        600.0
                    } else {
                        480.0
                    };
                    modal_window(ctx, "acc_add_modal", "添加账号", w, &mut open, |ui| {
                        render_add_modal(ui, p, st, &mut switch_to);
                    });
                }
                if !open {
                    st.cancel_waiting();
                }
            }
            ActiveAccountModal::Edit(st) => {
                let mut should_close = false;
                modal_window(ctx, "acc_edit_modal", "编辑账号", 480.0, &mut open, |ui| {
                    should_close = render_edit_modal(ui, p, st);
                });
                if should_close {
                    open = false;
                }
            }
            ActiveAccountModal::ImportFile(st) => {
                st.runner.poll();
                modal_window(ctx, "acc_import_file_modal", "从文件导入账号", 620.0, &mut open, |ui| {
                    render_import_file_modal(ui, p, st);
                });
                if !open && st.runner.running {
                    st.runner.cancel.store(true, Ordering::Relaxed);
                }
            }
            ActiveAccountModal::ImportText(st) => {
                st.runner.poll();
                modal_window(ctx, "acc_import_text_modal", "从文本导入账号", 600.0, &mut open, |ui| {
                    render_import_text_modal(ui, p, st);
                });
                if !open && st.runner.running {
                    st.runner.cancel.store(true, Ordering::Relaxed);
                }
            }
            ActiveAccountModal::Export(st) => {
                let mut should_close = false;
                modal_window(ctx, "acc_export_modal", "导出账号", 600.0, &mut open, |ui| {
                    should_close = render_export_modal(ui, p, st);
                });
                if should_close {
                    open = false;
                }
            }
            ActiveAccountModal::Test(st) => {
                st.poll();
                let mut should_close = false;
                modal_window(ctx, "acc_test_modal", "账号测活", 640.0, &mut open, |ui| {
                    should_close = render_test_modal(ui, p, st);
                });
                if should_close {
                    open = false;
                }
                if st.show_raw_modal {
                    let mut raw_open = true;
                    modal_window(ctx, "acc_test_raw_modal", "完整响应追踪 (ChatRawTrace)", 700.0, &mut raw_open, |ui| {
                        render_raw_trace_modal(ui, p, st);
                    });
                    st.show_raw_modal = raw_open;
                }
                if !open {
                    if let Some(tok) = &st.cancel_token {
                        tok.cancel();
                    }
                }
            }
            ActiveAccountModal::CreateApiKey(st) => {
                st.poll();
                modal_window(ctx, "acc_api_key_modal", "账号 API Key 管理", 560.0, &mut open, |ui| {
                    render_create_api_key_modal(ui, p, st);
                });
            }
            ActiveAccountModal::BatchCreateApiKey(st) => {
                st.poll();
                let title = tr("accountIo.batchApiKeyTitle", "批量生成 API Key");
                modal_window(ctx, "acc_batch_api_key_modal", &title, 680.0, &mut open, |ui| {
                    render_batch_create_api_key_modal(ui, p, st);
                });
                if !open && !st.rows.is_empty() && !st.saved_or_copied && !st.confirm_close {
                    // Protect unsaved keys unless user confirms
                    if st.rows.iter().any(|r| r.state == BatchItemState::Ok) {
                        st.confirm_close = true;
                        open = true;
                    }
                }
                if !open && st.running {
                    st.cancel.store(true, Ordering::Relaxed);
                }
            }
            ActiveAccountModal::Subscription(st) => {
                st.poll();
                if st.close_on_manage {
                    open = false;
                } else {
                    modal_window(ctx, "acc_sub_modal", "订阅与升级方案", 580.0, &mut open, |ui| {
                        render_subscription_modal(ui, p, st);
                    });
                }
            }
            ActiveAccountModal::BatchSubscription(st) => {
                st.poll();
                let title = tr("accountForms.batchSubTitle", "批量生成订阅链接");
                modal_window(ctx, "acc_batch_sub_modal", &title, 740.0, &mut open, |ui| {
                    render_batch_subscription_modal(ui, p, st);
                });
                if !open && st.running {
                    st.cancel.store(true, Ordering::Relaxed);
                }
            }
            ActiveAccountModal::UsageHistory(st) => {
                st.poll();
                modal_window(ctx, "acc_usage_hist_modal", "用量历史趋势", 680.0, &mut open, |ui| {
                    render_usage_history_modal(ui, p, st);
                });
            }
            ActiveAccountModal::BatchModels(st) => {
                st.poll();
                let title = tr("accounts.batchModels", "批量获取账号模型");
                modal_window(ctx, "acc_batch_models_modal", &title, 720.0, &mut open, |ui| {
                    render_batch_models_modal(ui, p, st, &mut switch_to);
                });
                if !open && st.running {
                    st.cancel.store(true, Ordering::Relaxed);
                }
            }
            ActiveAccountModal::BatchNote { account_ids, note } => {
                let mut should_close = false;
                modal_window(ctx, "acc_batch_note_modal", "批量修改备注", 440.0, &mut open, |ui| {
                    should_close = render_batch_note_modal(ui, p, account_ids, note);
                });
                if should_close {
                    open = false;
                }
            }
            ActiveAccountModal::BatchQuery { text } => {
                let mut should_close = false;
                modal_window(ctx, "acc_batch_query_modal", "批量查询", 480.0, &mut open, |ui| {
                    should_close = render_batch_query_modal(ui, p, text);
                });
                if should_close {
                    open = false;
                }
            }
            ActiveAccountModal::GroupManage(st) => {
                modal_window(ctx, "acc_group_manage_modal", "管理账号分组", 520.0, &mut open, |ui| {
                    render_group_manage_modal(ui, p, st);
                });
            }
            ActiveAccountModal::GroupPicker(st) => {
                let mut should_close = false;
                modal_window(ctx, "acc_group_picker_modal", "设置账号分组", 440.0, &mut open, |ui| {
                    should_close = render_group_picker_modal(ui, p, st, &mut switch_to);
                });
                if should_close {
                    open = false;
                }
            }
            ActiveAccountModal::ModelList(st) => {
                st.poll();
                modal_window(ctx, "acc_model_list_modal", "账号可用模型列表", 620.0, &mut open, |ui| {
                    render_model_list_modal(ui, p, st);
                });
            }
        }

        if let Some(req) = switch_to {
            self.open(req);
        } else if open {
            self.active = Some(modal);
        }
    }
}

// ============ 各模态窗具体渲染函数 ============

fn modal_alert(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    color: TagColor,
    title: &str,
    desc: Option<&str>,
) {
    let (bg, border, fg) = p.tag(color);
    let icon = match color {
        TagColor::Success => Icon::Check,
        TagColor::Warning | TagColor::Orange | TagColor::Error => Icon::AlertTriangle,
        _ => Icon::Info,
    };
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                paint_icon(ui.painter(), ir, icon, fg);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new(title).size(13.5).color(p.text_primary));
                    if let Some(d) = desc.filter(|s| !s.is_empty()) {
                        ui.label(RichText::new(d).size(12.0).color(p.text_secondary));
                    }
                });
            });
        });
}

#[allow(clippy::too_many_arguments)]
fn option_card(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    id_salt: &str,
    icon: Icon,
    icon_color: Color32,
    title: &str,
    tag: Option<&str>,
    desc: &str,
) -> bool {
    let id = ui.make_persistent_id(id_salt);
    let hovered = ui.ctx().read_response(id).is_some_and(|r| r.hovered());
    let border = if hovered { p.primary } else { p.border };
    let shadow = if hovered { hover_shadow(p) } else { Shadow::NONE };

    let frame = Frame::new()
        .fill(p.bg_code)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(10))
        .shadow(shadow)
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                Frame::new()
                    .fill(p.bg_card)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                        paint_icon(ui.painter(), ir, icon, icon_color);
                    });
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(strong(title, 14.0).color(p.text_primary));
                        if let Some(t) = tag {
                            let _ = ant_tag(ui, p, t, TagColor::Success);
                        }
                    });
                    ui.label(RichText::new(desc).size(12.0).color(p.text_muted));
                });
            });
        });

    let resp = ui.interact(frame.response.rect, id, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

fn render_add_modal(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    st: &mut AddModalState,
    switch_to: &mut Option<AccountModalRequest>,
) {
    match st.step {
        AddStep::Method => {
            ui.label(RichText::new("选择一种方式来添加你的 Kiro 账号").size(13.0).color(p.text_muted));
            ui.add_space(12.0);
            if option_card(
                ui,
                p,
                "add_opt_online",
                Icon::Globe,
                p.text_primary,
                "在线登录",
                Some("推荐"),
                "打开浏览器授权，自动获取凭证",
            ) {
                st.step = AddStep::Online;
            }
            ui.add_space(8.0);
            if option_card(
                ui,
                p,
                "add_opt_oidc",
                Icon::Key,
                p.text_primary,
                "OIDC 凭证",
                None,
                "手动填写 Refresh Token 等凭据",
            ) {
                st.error = None;
                st.step = AddStep::Oidc;
            }
            ui.add_space(8.0);
            if option_card(
                ui,
                p,
                "add_opt_local",
                Icon::Download,
                p.text_primary,
                "本地 Kiro 凭证",
                None,
                "读取 Kiro IDE 已登录的账号",
            ) {
                st.load_local();
            }

            ui.add_space(12.0);
            ui.label(RichText::new("或批量导入已有账号").size(12.0).color(p.text_muted));
            ui.add_space(6.0);
            if option_card(
                ui,
                p,
                "add_opt_file",
                Icon::Folder,
                p.text_primary,
                "从文件导入",
                None,
                "支持 JSON / 精简 JSON / 卡密 / CSV / TXT",
            ) {
                *switch_to = Some(AccountModalRequest::ImportFile);
            }
            ui.add_space(8.0);
            if option_card(
                ui,
                p,
                "add_opt_text",
                Icon::FileText,
                p.text_primary,
                "从文本导入",
                None,
                "直接粘贴多行凭据或 JSON 内容",
            ) {
                *switch_to = Some(AccountModalRequest::ImportText);
            }
        }
        AddStep::Online => {
            ui.horizontal(|ui| {
                if ant_button(ui, p, "← 返回", BtnKind::Text, BtnSize::Small, None).clicked() {
                    st.step = AddStep::Method;
                }
                ui.label(strong("选择在线登录方式", 15.0).color(p.text_primary));
            });
            ui.add_space(10.0);

            Frame::new()
                .fill(p.bg_code)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                        paint_icon(ui.painter(), ir, Icon::Shield, p.text_primary);
                        ui.label(RichText::new("隐私 / 无痕模式").size(13.0).color(p.text_primary));
                        ui.label(
                            RichText::new("用无痕窗口打开，避免复用已登录身份")
                                .size(12.0)
                                .color(p.text_muted),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ant_switch(ui, p, &mut st.private_mode).changed() {
                                set_settings(json!({ "loginPrivateMode": st.private_mode }));
                            }
                        });
                    });
                });

            ui.add_space(10.0);
            if option_card(
                ui,
                p,
                "online_google",
                Icon::Globe,
                Color32::from_rgb(0xea, 0x43, 0x35),
                "Google",
                None,
                "使用 Google 账号通过浏览器授权登录",
            ) {
                st.start_online(OnlineKind::Google);
            }
            ui.add_space(8.0);
            if option_card(
                ui,
                p,
                "online_github",
                Icon::Terminal,
                p.text_primary,
                "GitHub",
                None,
                "使用 GitHub 账号通过浏览器授权登录",
            ) {
                st.start_online(OnlineKind::Github);
            }
            ui.add_space(8.0);
            if option_card(
                ui,
                p,
                "online_builder",
                Icon::Server,
                Color32::from_rgb(0xff, 0x99, 0x00),
                "AWS Builder ID",
                None,
                "通过 AWS Builder ID 设备授权登录",
            ) {
                st.start_online(OnlineKind::BuilderId);
            }
            ui.add_space(8.0);
            if option_card(
                ui,
                p,
                "online_ent",
                Icon::Users,
                p.primary,
                "AWS IAM Identity Center (Enterprise)",
                None,
                "使用企业 SSO Start URL 登录",
            ) {
                st.step = AddStep::Enterprise;
            }

            ui.add_space(10.0);
            modal_alert(
                ui,
                p,
                TagColor::Warning,
                "Google / GitHub 登录期间会临时接管 kiro:// 协议以接收回调，流程结束后自动归还给 Kiro IDE。",
                None,
            );
        }
        AddStep::Enterprise => {
            ui.horizontal(|ui| {
                if ant_button(ui, p, "← 返回", BtnKind::Text, BtnSize::Small, None).clicked() {
                    st.step = AddStep::Online;
                }
                ui.label(strong("Enterprise SSO 登录配置", 15.0).color(p.text_primary));
            });
            ui.add_space(10.0);
            ui.label(RichText::new("SSO Start URL").size(13.0).color(p.text_primary));
            ui.add_space(3.0);
            ui.add(
                egui::TextEdit::singleline(&mut st.enterprise_start_url)
                    .desired_width(f32::INFINITY)
                    .hint_text("https://d-xxxxxxxxxx.awsapps.com/start"),
            );
            ui.add_space(10.0);
            region_selector(ui, "add_ent_region", &mut st.region);
            ui.add_space(14.0);
            let valid = !st.enterprise_start_url.trim().is_empty();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled_ui(valid, |ui| {
                        ant_button(ui, p, "打开浏览器授权", BtnKind::Primary, BtnSize::Large, None)
                    })
                    .inner
                    .clicked()
                {
                    set_settings(json!({
                        "enterpriseStartUrl": st.enterprise_start_url.trim(),
                        "enterpriseRegion": st.region,
                    }));
                    st.start_online(OnlineKind::Enterprise);
                }
            });
        }
        AddStep::Waiting => {
            ui.vertical_centered(|ui| {
                ui.add_space(8.0);
                ui.spinner();
                ui.add_space(8.0);
                ui.label(strong(&st.waiting_status, 14.5).color(p.text_primary));
                if let Some(browser) = &st.waiting_browser {
                    ui.label(RichText::new(format!("浏览器: {browser}")).size(12.0).color(p.text_muted));
                }
            });
            ui.add_space(10.0);
            if let Some(code) = &st.waiting_code {
                Frame::new()
                    .fill(p.bg_code)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("授权码:").size(13.0).color(p.text_muted));
                            ui.label(strong(code, 20.0).monospace().color(p.primary));
                            if ant_button(ui, p, "复制", BtnKind::Text, BtnSize::Small, Some(Icon::Copy)).clicked() {
                                let _ = copy_to_clipboard(code);
                                toast("success", "已复制授权码");
                            }
                        });
                    });
                ui.add_space(8.0);
            }
            if !st.waiting_url.is_empty() {
                ui.horizontal(|ui| {
                    if ant_button(ui, p, "重新打开浏览器", BtnKind::Default, BtnSize::Middle, Some(Icon::Refresh)).clicked() {
                        let url = st.waiting_url.clone();
                        let priv_mode = st.private_mode;
                        spawn(async move {
                            let _ = open_url(&url, Some(priv_mode)).await;
                        });
                    }
                    if ant_button(ui, p, "复制链接", BtnKind::Default, BtnSize::Middle, Some(Icon::Copy)).clicked() {
                        let _ = copy_to_clipboard(&st.waiting_url);
                        toast("success", "已复制授权链接");
                    }
                });
            }
            if let Some(err) = &st.waiting_error {
                ui.add_space(8.0);
                modal_alert(ui, p, TagColor::Error, err, Some("可以重试，或返回选择其它登录方式"));
            }
            ui.add_space(12.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ant_button(ui, p, "取消", BtnKind::Default, BtnSize::Middle, None).clicked() {
                    let k = st.waiting_kind;
                    st.cancel_waiting();
                    st.step = if k == OnlineKind::Enterprise {
                        AddStep::Enterprise
                    } else {
                        AddStep::Online
                    };
                }
                if st.waiting_error.is_some()
                    && ant_button(ui, p, "重试", BtnKind::Primary, BtnSize::Middle, None).clicked()
                {
                    let k = st.waiting_kind;
                    st.start_online(k);
                }
            });
        }
        AddStep::Oidc | AddStep::Local => {
            let is_local = st.step == AddStep::Local;
            ui.horizontal(|ui| {
                if ant_button(ui, p, "← 返回", BtnKind::Text, BtnSize::Small, None).clicked() {
                    st.step = AddStep::Method;
                }
                ui.label(
                    strong(
                        if is_local { "本地 Kiro 凭证" } else { "OIDC 凭证" },
                        15.0,
                    )
                    .color(p.text_primary),
                );
                if is_local && ant_button(ui, p, "重新读取本机", BtnKind::Link, BtnSize::Small, Some(Icon::Refresh)).clicked() {
                    st.load_local();
                }
            });
            ui.add_space(10.0);

            ui.horizontal(|ui| {
                ui.label(RichText::new("登录方式:").size(13.0));
                egui::ComboBox::from_id_salt(Id::NULL.with("add_oidc_provider"))
                    .selected_text(&st.provider)
                    .show_ui(ui, |ui| {
                        for p_opt in ["BuilderId", "Google", "Github", "Enterprise"] {
                            ui.selectable_value(&mut st.provider, p_opt.to_string(), p_opt);
                        }
                    });
                region_selector(ui, "add_oidc_region", &mut st.region);
            });
            ui.add_space(8.0);

            ui.label(RichText::new("Refresh Token *").size(13.0));
            ui.add_space(2.0);
            egui::ScrollArea::vertical()
                .id_salt(Id::NULL.with("add_oidc_rt_scroll"))
                .max_height(120.0)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut st.refresh_token)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .font(egui::TextStyle::Monospace)
                            .hint_text("请输入 Refresh Token"),
                    );
                });

            if !is_social_idp(&st.provider) {
                ui.add_space(8.0);
                ui.columns(2, |cols| {
                    cols[0].label(RichText::new("Client ID *").size(13.0));
                    cols[0].add(
                        egui::TextEdit::singleline(&mut st.client_id)
                            .desired_width(f32::INFINITY)
                            .hint_text("请输入 Client ID"),
                    );
                    cols[1].label(RichText::new("Client Secret *").size(13.0));
                    cols[1].add(
                        egui::TextEdit::singleline(&mut st.client_secret)
                            .password(true)
                            .desired_width(f32::INFINITY)
                            .hint_text("请输入 Client Secret"),
                    );
                });
            }

            ui.add_space(8.0);
            ui.columns(2, |cols| {
                cols[0].label(RichText::new("昵称（可选）").size(13.0));
                cols[0].add(
                    egui::TextEdit::singleline(&mut st.nickname)
                        .desired_width(f32::INFINITY)
                        .hint_text("留空则使用邮箱前缀"),
                );
                cols[1].label(RichText::new("注册密码（可选）").size(13.0));
                cols[1].add(
                    egui::TextEdit::singleline(&mut st.password)
                        .password(true)
                        .desired_width(f32::INFINITY)
                        .hint_text("仅本地保存备查"),
                );
            });

            if let Some(err) = &st.error {
                ui.add_space(8.0);
                modal_alert(ui, p, TagColor::Error, err, None);
            }

            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let lbl = if st.submitting { "正在校验…" } else { "校验并添加" };
                if ui
                    .add_enabled_ui(!st.submitting, |ui| {
                        ant_button(ui, p, lbl, BtnKind::Primary, BtnSize::Middle, Some(Icon::Check))
                    })
                    .inner
                    .clicked()
                {
                    st.verify_and_save_manual();
                }
                if ant_button(ui, p, "返回", BtnKind::Default, BtnSize::Middle, None).clicked() {
                    st.step = AddStep::Method;
                }
            });
        }
    }
}

fn render_edit_modal(ui: &mut egui::Ui, p: &ThemePalette, st: &mut EditModalState) -> bool {
    ui.label("昵称:");
    ui.add(egui::TextEdit::singleline(&mut st.nickname).desired_width(f32::INFINITY));
    ui.label("密码:");
    ui.add(
        egui::TextEdit::singleline(&mut st.password)
            .password(true)
            .desired_width(f32::INFINITY),
    );
    ui.label("备注:");
    egui::ScrollArea::vertical()
        .id_salt(Id::NULL.with("edit_acc_note_scroll"))
        .max_height(96.0)
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut st.note)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            );
        });
    ui.add_space(4.0);
    region_selector(ui, "edit_acc_region", &mut st.region);
    ui.label("RefreshToken:");
    egui::ScrollArea::vertical()
        .id_salt(Id::NULL.with("edit_acc_rt_scroll"))
        .max_height(120.0)
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut st.refresh_token)
                    .desired_rows(3)
                    .desired_width(f32::INFINITY)
                    .font(egui::TextStyle::Monospace),
            );
        });
    ui.label("ClientId:");
    ui.add(egui::TextEdit::singleline(&mut st.client_id).desired_width(f32::INFINITY));
    ui.label("ClientSecret:");
    ui.add(
        egui::TextEdit::singleline(&mut st.client_secret)
            .password(true)
            .desired_width(f32::INFINITY),
    );

    if let Some(err) = &st.error {
        ui.add_space(6.0);
        modal_alert(ui, p, TagColor::Error, err, None);
    }

    ui.add_space(12.0);
    let mut saved = false;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if ant_button(ui, p, "保存修改", BtnKind::Primary, BtnSize::Middle, None).clicked() {
            if st.refresh_token.trim().is_empty() {
                st.error = Some("RefreshToken 不能为空".to_string());
                return;
            }
            let mut store = get_account_data();
            if let Some(acc) = store.accounts.iter_mut().find(|a| a.id == st.account_id) {
                acc.nickname = (!st.nickname.trim().is_empty()).then(|| st.nickname.trim().to_string());
                acc.password = (!st.password.trim().is_empty()).then(|| st.password.trim().to_string());
                acc.note = (!st.note.trim().is_empty()).then(|| st.note.trim().to_string());
                acc.credentials.refresh_token = st.refresh_token.trim().to_string();
                acc.credentials.client_id = (!st.client_id.trim().is_empty()).then(|| st.client_id.trim().to_string());
                acc.credentials.client_secret = (!st.client_secret.trim().is_empty()).then(|| st.client_secret.trim().to_string());
                acc.credentials.region = Some(st.region.clone());
            }
            set_account_data(store);
            toast("success", "账号信息已保存");
            saved = true;
        }
    });
    saved
}

fn render_import_file_modal(ui: &mut egui::Ui, p: &ThemePalette, st: &mut ImportFileState) {
    ui.horizontal(|ui| {
        if ui
            .add_enabled_ui(!st.runner.running, |ui| {
                ant_button(ui, p, "选择文件 (支持多选)", BtnKind::Primary, BtnSize::Middle, Some(Icon::Folder))
            })
            .inner
            .clicked()
        {
            if let Some(paths) = rfd::FileDialog::new()
                .add_filter("凭据文件", &["json", "txt", "csv"])
                .pick_files()
            {
                for path in paths {
                    let name = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("unknown")
                        .to_string();
                    let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    match std::fs::read_to_string(&path) {
                        Ok(raw) => {
                            let parsed = parse_import_content(&raw);
                            let kind_label = if let Some(ref full) = parsed.full_accounts {
                                format!("完整备份 ({} 个账号)", full.len())
                            } else {
                                format!("凭据列表 ({} 条)", parsed.items.len())
                            };
                            st.files.push(ParsedFileEntry {
                                name,
                                bytes,
                                kind_label,
                                items: parsed.items,
                                full_accounts: parsed.full_accounts,
                                full_groups: parsed.full_groups,
                                error: None,
                            });
                        }
                        Err(e) => {
                            st.files.push(ParsedFileEntry {
                                name,
                                bytes,
                                kind_label: "读取失败".to_string(),
                                items: Vec::new(),
                                full_accounts: None,
                                full_groups: Vec::new(),
                                error: Some(e.to_string()),
                            });
                        }
                    }
                }
            }
        }
        if !st.files.is_empty() && !st.runner.running && ui.small_button("清空列表").clicked() {
            st.files.clear();
        }
    });

    ui.add_space(6.0);
    if !st.files.is_empty() {
        let mut remove_idx: Option<usize> = None;
        egui::ScrollArea::vertical()
            .id_salt(Id::NULL.with("import_files_list"))
            .max_height(150.0)
            .show(ui, |ui| {
                for (idx, f) in st.files.iter().enumerate() {
                    section_card(ui, p, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&f.name).strong());
                            ui.label(RichText::new(format_bytes(f.bytes)).small().color(p.text_muted));
                            let _ = ant_tag(
                                ui,
                                p,
                                &f.kind_label,
                                if f.error.is_some() { TagColor::Error } else { TagColor::Processing },
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if !st.runner.running && ui.small_button("移除").clicked() {
                                    remove_idx = Some(idx);
                                }
                            });
                        });
                        if let Some(err) = &f.error {
                            ui.label(RichText::new(err).small().color(p.danger));
                        }
                    });
                    ui.add_space(4.0);
                }
            });
        if let Some(idx) = remove_idx {
            st.files.remove(idx);
        }
    } else {
        ui.label(
            RichText::new("支持标准导出 JSON、OIDC JSON 数组、卡密（email----pass----token----provider）、CSV/TXT。")
                .small()
                .color(p.text_muted),
        );
    }

    ui.add_space(6.0);
    let total_items: usize = st.files.iter().map(|f| f.items.len()).sum();
    let total_full: usize = st
        .files
        .iter()
        .filter_map(|f| f.full_accounts.as_ref().map(Vec::len))
        .sum();

    ui.horizontal(|ui| {
        let conc = batch_concurrency_stepper(ui, p, st.runner.running);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if st.runner.running {
                if ant_button(
                    ui,
                    p,
                    &tr("accountIo.abort", "中止"),
                    BtnKind::Danger,
                    BtnSize::Middle,
                    None,
                )
                .clicked()
                {
                    st.runner.cancel.store(true, Ordering::Relaxed);
                }
            } else {
                let can_go = total_items > 0 || total_full > 0;
                if ui
                    .add_enabled_ui(can_go, |ui| {
                        ant_button(
                            ui,
                            p,
                            &format!("开始导入 ({} 项)", total_items + total_full),
                            BtnKind::Primary,
                            BtnSize::Middle,
                            None,
                        )
                    })
                    .inner
                    .clicked()
                {
                    let mut full_merged = 0usize;
                    for f in &st.files {
                        if let Some(accs) = &f.full_accounts {
                            full_merged += merge_full_backup(accs, &f.full_groups);
                        }
                    }
                    if full_merged > 0 {
                        toast("success", format!("已合并恢复 {full_merged} 个完整备份账号"));
                    }
                    let items: Vec<AccountImportItem> = st
                        .files
                        .iter()
                        .flat_map(|f| f.items.iter().cloned())
                        .collect();
                    if !items.is_empty() {
                        st.runner.start(items, conc);
                    }
                }
            }
        });
    });

    ui.add_space(8.0);
    st.runner.render_status_ui(ui, p);
}

fn render_import_text_modal(ui: &mut egui::Ui, p: &ThemePalette, st: &mut ImportTextState) {
    ui.label("粘贴账号凭据或 JSON 内容:");
    let mut text_changed = false;
    egui::ScrollArea::vertical()
        .id_salt("acc_import_text_scroll")
        .max_height(220.0)
        .show(ui, |ui| {
            let resp = ui.add(
                egui::TextEdit::multiline(&mut st.raw)
                    .desired_rows(8)
                    .desired_width(f32::INFINITY)
                    .font(egui::TextStyle::Monospace)
                    .hint_text("支持 JSON / OIDC 数组 / email----password----refreshToken----provider / 每行一条"),
            );
            text_changed = resp.changed();
        });
    st.refresh_parse_cache(text_changed);
    let full_cnt = st.cached_full_cnt;
    let item_cnt = st.cached_item_cnt;

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if full_cnt > 0 {
            let _ = ant_tag(ui, p, &format!("识别完整备份: {full_cnt} 个"), TagColor::Processing);
        }
        if item_cnt > 0 {
            let _ = ant_tag(ui, p, &format!("识别凭据条目: {item_cnt} 条"), TagColor::Purple);
        }
        let conc = batch_concurrency_stepper(ui, p, st.runner.running);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if st.runner.running {
                if ant_button(
                    ui,
                    p,
                    &tr("accountIo.abort", "中止"),
                    BtnKind::Danger,
                    BtnSize::Middle,
                    None,
                )
                .clicked()
                {
                    st.runner.cancel.store(true, Ordering::Relaxed);
                }
            } else {
                let can_go = full_cnt > 0 || item_cnt > 0;
                if ui
                    .add_enabled_ui(can_go, |ui| {
                        ant_button(ui, p, "开始导入", BtnKind::Primary, BtnSize::Middle, None)
                    })
                    .inner
                    .clicked()
                {
                    let parsed = parse_import_content(&st.raw);
                    if let Some(accs) = parsed.full_accounts {
                        let merged = merge_full_backup(&accs, &parsed.full_groups);
                        toast("success", format!("已导入 {merged} 个完整备份账号"));
                    }
                    if !parsed.items.is_empty() {
                        st.runner.start(parsed.items, conc);
                    }
                }
            }
        });
    });

    ui.add_space(8.0);
    st.runner.render_status_ui(ui, p);
}

fn render_export_modal(ui: &mut egui::Ui, p: &ThemePalette, st: &mut ExportModalState) -> bool {
    let store = get_account_data_arc();
    let targets: Vec<Account> = if st.account_ids.is_empty() {
        store
            .accounts
            .iter()
            .filter(|a| !is_account_trashed(a))
            .cloned()
            .collect()
    } else {
        let set: HashSet<&str> = st.account_ids.iter().map(String::as_str).collect();
        store
            .accounts
            .iter()
            .filter(|a| set.contains(a.id.as_str()))
            .cloned()
            .collect()
    };
    let groups = store.groups.as_deref().unwrap_or(&[]);

    ui.label(RichText::new(format!("将导出 {} 个账号", targets.len())).strong());
    ui.add_space(6.0);

    ui.horizontal_wrapped(|ui| {
        ui.label("格式:");
        for (fmt, label) in [
            (ExportFormat::Json, "完整 JSON"),
            (ExportFormat::Oidc, "OIDC 精简 JSON"),
            (ExportFormat::Kami, "卡密 (----)"),
            (ExportFormat::Txt, "TXT (逗号)"),
            (ExportFormat::Csv, "CSV"),
            (ExportFormat::Clipboard, "纯文本剪贴板"),
        ] {
            if chip_toggle(ui, p, label, st.format == fmt).clicked() {
                st.format = fmt;
                st.persist_prefs();
            }
        }
    });

    ui.add_space(6.0);
    if !st.format.is_field_format() {
        ui.checkbox(&mut st.include_credentials, "包含认证凭据 (AccessToken / RefreshToken / ClientSecret)");
    } else {
        // ExportFieldPicker
        section_card(ui, p, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("导出字段与顺序").strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("恢复默认").clicked() {
                        st.fields = default_export_fields();
                        st.persist_prefs();
                    }
                });
            });
            ui.add_space(4.0);
            let mut move_op: Option<(usize, isize)> = None;
            let mut toggled = false;
            let len = st.fields.len();
            egui::ScrollArea::vertical()
                .id_salt(Id::NULL.with("export_field_picker"))
                .max_height(150.0)
                .show(ui, |ui| {
                    for (idx, item) in st.fields.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            if ui.checkbox(&mut item.on, item.key.label()).changed() {
                                toggled = true;
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if idx + 1 < len && ui.small_button("↓").clicked() {
                                    move_op = Some((idx, 1));
                                }
                                if idx > 0 && ui.small_button("↑").clicked() {
                                    move_op = Some((idx, -1));
                                }
                            });
                        });
                    }
                });
            if let Some((idx, dir)) = move_op {
                let target = (idx as isize + dir) as usize;
                st.fields.swap(idx, target);
                toggled = true;
            }
            if toggled {
                st.persist_prefs();
            }
        });
    }

    if targets.len() > 1 && st.format != ExportFormat::Clipboard {
        ui.add_space(4.0);
        ui.checkbox(&mut st.split_zip, "按账号拆分为独立文件并打包 ZIP");
    }

    let content = build_export_content(
        st.format,
        &targets,
        st.include_credentials,
        env!("CARGO_PKG_VERSION"),
        groups,
        &st.fields,
    );

    ui.add_space(6.0);
    ui.label(RichText::new("导出预览:").small().color(p.text_muted));
    let preview: String = content.chars().take(600).collect();
    egui::ScrollArea::vertical()
        .id_salt(Id::NULL.with("export_preview"))
        .max_height(110.0)
        .show(ui, |ui| {
            ui.label(RichText::new(preview).small().monospace());
        });

    ui.add_space(8.0);
    let mut done = false;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if st.format != ExportFormat::Clipboard {
            if ui
                .add_enabled_ui(!targets.is_empty(), |ui| {
                    ant_button(
                        ui,
                        p,
                        if st.split_zip && targets.len() > 1 { "导出 ZIP" } else { "保存文件" },
                        BtnKind::Primary,
                        BtnSize::Middle,
                        None,
                    )
                })
                .inner
                .clicked()
            {
                if st.split_zip && targets.len() > 1 {
                    let bundle = build_split_bundle(
                        st.format,
                        &targets,
                        st.include_credentials,
                        env!("CARGO_PKG_VERSION"),
                        groups,
                        &st.fields,
                    );
                    let fname = bundle_filename(&targets);
                    crate::runtime::spawn(async move {
                        match export_to_zip(&bundle, &fname).await {
                            Ok(v) if v.get("saved").and_then(|s| s.as_bool()) == Some(true) => {
                                toast("success", "ZIP 导出成功");
                            }
                            Ok(_) => {}
                            Err(e) => toast("error", format!("导出 ZIP 失败: {e}")),
                        }
                    });
                    done = true;
                } else {
                    let fname = export_filename(st.format, &targets);
                    let c_clone = content.clone();
                    crate::runtime::spawn(async move {
                        match export_to_file(&c_clone, &fname).await {
                            Ok(v) if v.get("saved").and_then(|s| s.as_bool()) == Some(true) => {
                                toast("success", "导出文件成功");
                            }
                            Ok(_) => {}
                            Err(e) => toast("error", format!("导出失败: {e}")),
                        }
                    });
                    done = true;
                }
            }
        }

        if ui
            .add_enabled(!targets.is_empty(), egui::Button::new("复制到剪贴板"))
            .clicked()
        {
            match copy_to_clipboard(&content) {
                Ok(()) => {
                    toast("success", format!("已复制 {} 个账号的导出内容", targets.len()));
                    if st.format == ExportFormat::Clipboard {
                        done = true;
                    }
                }
                Err(e) => toast("error", format!("复制失败: {e}")),
            }
        }
    });
    done
}

fn render_test_modal(ui: &mut egui::Ui, p: &ThemePalette, st: &mut AccountTestState) -> bool {
    let store = get_account_data_arc();
    let settings = get_settings();
    let account_label = store
        .accounts
        .iter()
        .find(|a| a.id == st.account_id)
        .map(|a| display_email(&a.email, settings.privacy_mode))
        .unwrap_or_else(|| st.account_id.clone());

    modal_alert(
        ui,
        p,
        TagColor::Processing,
        &format!("当前账号：{account_label}"),
        None,
    );
    ui.add_space(12.0);

    if st.loading_models {
        ui.vertical_centered(|ui| {
            ui.add_space(48.0);
            ui.spinner();
            ui.add_space(8.0);
            ui.label(RichText::new("正在拉取该账号可用的模型…").size(13.0).color(p.text_muted));
            ui.add_space(48.0);
        });
        return false;
    }

    if let Some(err) = st.models_error.clone() {
        modal_alert(ui, p, TagColor::Error, "模型列表拉取失败", Some(&err));
        ui.add_space(12.0);
        let mut close_now = false;
        let mut retry = false;
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ant_button(ui, p, "重试", BtnKind::Primary, BtnSize::Middle, Some(Icon::Refresh)).clicked() {
                retry = true;
            }
            if ant_button(ui, p, "关闭", BtnKind::Default, BtnSize::Middle, None).clicked() {
                close_now = true;
            }
        });
        if retry {
            st.load_models();
        }
        return close_now;
    }

    ui.label(RichText::new(format!("模型（{}个）", st.models.len())).size(13.0).color(p.text_primary));
    ui.add_space(4.0);
    let mut reload_models = false;
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut st.model_search)
                .desired_width(130.0)
                .hint_text("搜索模型…"),
        );
        let needle = st.model_search.trim().to_lowercase();
        let filtered_models: Vec<KiroModelInfo> = st
            .models
            .iter()
            .filter(|m| {
                needle.is_empty()
                    || m.model_id.to_lowercase().contains(&needle)
                    || m.model_name
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
            })
            .cloned()
            .collect();

        let selected_label = st
            .models
            .iter()
            .find(|m| m.model_id == st.selected_model_id)
            .map(|m| match &m.model_name {
                Some(n) if n != &m.model_id => format!("{n} ({})", m.model_id),
                _ => m.model_id.clone(),
            })
            .unwrap_or_else(|| "选择模型".to_string());

        let mut changed_model: Option<KiroModelInfo> = None;
        egui::ComboBox::from_id_salt(Id::NULL.with("acc_test_model_cb"))
            .selected_text(selected_label)
            .width(260.0)
            .show_ui(ui, |ui| {
                for m in &filtered_models {
                    let lbl = match &m.model_name {
                        Some(n) if n != &m.model_id => format!("{n} ({})", m.model_id),
                        _ => m.model_id.clone(),
                    };
                    if ui
                        .selectable_value(&mut st.selected_model_id, m.model_id.clone(), lbl)
                        .clicked()
                    {
                        changed_model = Some(m.clone());
                    }
                }
            });
        if let Some(m) = changed_model {
            st.sync_effort_default(&m);
        }

        if let Some(eff) = st
            .models
            .iter()
            .find(|m| m.model_id == st.selected_model_id)
            .and_then(|m| m.effort.clone())
        {
            egui::ComboBox::from_id_salt(Id::NULL.with("acc_test_effort_cb"))
                .selected_text(&st.selected_effort)
                .width(86.0)
                .show_ui(ui, |ui| {
                    for opt in &eff.options {
                        ui.selectable_value(&mut st.selected_effort, opt.clone(), opt);
                    }
                });
        }

        if ui
            .add_enabled_ui(!st.running, |ui| {
                ant_button(ui, p, "", BtnKind::Default, BtnSize::Middle, Some(Icon::Refresh))
            })
            .inner
            .on_hover_text("重新从 Kiro 官方拉取模型列表")
            .clicked()
        {
            reload_models = true;
        }
    });
    if reload_models {
        st.load_models();
    }

    ui.add_space(10.0);
    ui.label(RichText::new("发送内容").size(13.0).color(p.text_primary));
    ui.add_space(4.0);
    egui::ScrollArea::vertical()
        .id_salt(Id::NULL.with("acc_test_prompt_scroll"))
        .max_height(120.0)
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut st.prompt)
                    .desired_rows(3)
                    .desired_width(f32::INFINITY),
            );
        });

    ui.add_space(10.0);
    Frame::new()
        .fill(p.bg_card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical()
                .id_salt(Id::NULL.with("acc_test_output"))
                .max_height(170.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    if st.stream_output.is_empty() {
                        let hint = if st.running {
                            "等待模型返回…"
                        } else {
                            "点击「开始测试」后这里会实时显示流式回复"
                        };
                        ui.label(RichText::new(hint).size(12.5).color(p.text_muted));
                    } else {
                        ui.label(RichText::new(&st.stream_output).size(13.0).color(p.text_primary));
                    }
                });
        });

    if let Some(res) = &st.result {
        ui.add_space(10.0);
        let summary = format!(
            "账号可用：{} · 首字 {} ms · 总耗时 {} ms · 共 {} 字",
            res.endpoint,
            res.first_byte_ms,
            res.total_ms,
            res.text.chars().count()
        );
        let detail = res
            .thinking_chars
            .filter(|&c| c > 0)
            .map(|c| format!("含思考过程 {c} 字"));
        modal_alert(ui, p, TagColor::Success, &summary, detail.as_deref());
    } else if let Some(err) = &st.error {
        ui.add_space(10.0);
        modal_alert(ui, p, TagColor::Error, err, None);
    }

    ui.add_space(14.0);
    let mut close_now = false;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if st.running {
            if ant_button(ui, p, "中止", BtnKind::Danger, BtnSize::Middle, None).clicked() {
                if let Some(tok) = &st.cancel_token {
                    tok.cancel();
                }
            }
        } else {
            let can_run = !st.selected_model_id.is_empty() && !st.prompt.trim().is_empty();
            if ui
                .add_enabled_ui(can_run, |ui| {
                    ant_button(ui, p, "开始测试", BtnKind::Primary, BtnSize::Middle, Some(Icon::Zap))
                })
                .inner
                .clicked()
            {
                st.start_test();
            }
        }
        if ant_button(ui, p, "关闭", BtnKind::Default, BtnSize::Middle, None).clicked() {
            if st.running {
                if let Some(tok) = &st.cancel_token {
                    tok.cancel();
                }
            }
            close_now = true;
        }
        if st.raw_trace.is_some()
            && ant_button(ui, p, "查看完整响应", BtnKind::Default, BtnSize::Middle, None).clicked()
        {
            st.show_raw_modal = true;
        }
    });
    close_now
}

fn render_raw_trace_modal(ui: &mut egui::Ui, p: &ThemePalette, st: &mut AccountTestState) {
    let Some(trace) = &st.raw_trace else {
        ui.label("暂无原始追踪记录");
        return;
    };
    ui.horizontal(|ui| {
        ui.checkbox(&mut st.raw_show_auth, "显示 Authorization 明文");
        ui.checkbox(&mut st.raw_show_all_frames, "展示全部帧明细");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.small_button("复制脱敏 JSON").clicked() {
                let mut cloned = trace.clone();
                for att in &mut cloned.attempts {
                    for (k, v) in &mut att.request_headers {
                        if k.eq_ignore_ascii_case("authorization") {
                            *v = mask_key(v);
                        }
                    }
                }
                if let Ok(json_str) = serde_json::to_string_pretty(&cloned) {
                    let _ = copy_to_clipboard(&json_str);
                    toast("success", "已复制脱敏追踪 JSON");
                }
            }
        });
    });
    ui.add_space(6.0);
    egui::ScrollArea::vertical()
        .id_salt(Id::NULL.with("raw_trace_scroll"))
        .max_height(380.0)
        .show(ui, |ui| {
            for (idx, att) in trace.attempts.iter().enumerate() {
                section_card(ui, p, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(format!("Attempt #{}", idx + 1)).strong());
                        let _ = ant_tag(
                            ui,
                            p,
                            &att.outcome,
                            if att.outcome == "success" { TagColor::Success } else { TagColor::Error },
                        );
                        if let Some(code) = att.status {
                            let _ = ant_tag(ui, p, &format!("HTTP {code}"), TagColor::Processing);
                        }
                        let _ = ant_tag(ui, p, &format!("{}ms", att.duration_ms), TagColor::Default);
                    });
                    ui.label(RichText::new(&att.url).small().monospace());
                    if let Some(err) = &att.error {
                        ui.label(RichText::new(err).small().color(p.danger));
                    }
                    ui.label(RichText::new("Request Headers:").small().color(p.text_muted));
                    for (k, v) in &att.request_headers {
                        let shown = if !st.raw_show_auth && k.eq_ignore_ascii_case("authorization") {
                            mask_key(v)
                        } else {
                            v.clone()
                        };
                        ui.label(RichText::new(format!("  {k}: {shown}")).small().monospace());
                    }
                    if let Some(body) = &att.body {
                        ui.label(RichText::new(format!("Body: {body}")).small().monospace());
                    }
                    ui.label(RichText::new(format!("Frames: {} 个", att.frames.len())).small().color(p.text_muted));
                    let limit = if st.raw_show_all_frames { att.frames.len() } else { 8 };
                    for f in att.frames.iter().take(limit) {
                        ui.label(
                            RichText::new(format!("  [{}] {}", f.frame_type, f.payload))
                                .small()
                                .monospace(),
                        );
                    }
                });
                ui.add_space(6.0);
            }
        });
}

fn render_create_api_key_modal(ui: &mut egui::Ui, p: &ThemePalette, st: &mut CreateApiKeyState) {
    if let Some(created) = st.created_result.clone() {
        section_card(ui, p, |ui| {
            ui.label(RichText::new("新生成的 API Key 明文（请立即保存）").strong().color(p.success));
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&created.api_key).monospace().strong());
                if ui.small_button("复制 Key").clicked() {
                    let _ = copy_to_clipboard(&created.api_key);
                    toast("success", "已复制 API Key");
                }
                if ui.small_button("添加到 API Key 管理").clicked() {
                    st.add_gw_open = !st.add_gw_open;
                    st.gw_region = created.region.clone();
                    st.gw_note = created.label.clone();
                }
            });
            if st.add_gw_open {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    region_selector(ui, "create_ak_gw_reg", &mut st.gw_region);
                    ui.add(
                        egui::TextEdit::singleline(&mut st.gw_note)
                            .desired_width(140.0)
                            .hint_text("备注（可选）"),
                    );
                    if ui
                        .add_enabled(!st.gw_busy, egui::Button::new("确认添加并同步"))
                        .clicked()
                    {
                        st.gw_busy = true;
                        let key_val = created.api_key.clone();
                        let reg = st.gw_region.clone();
                        let note = (!st.gw_note.trim().is_empty()).then(|| st.gw_note.trim().to_string());
                        let queue = Arc::clone(&st.queue);
                        spawn(async move {
                            let res = match add_key(&key_val, note.as_deref(), Some(&reg)) {
                                Ok(gw) => {
                                    if let Some(added) = gw.keys.iter().find(|k| k.key == key_val) {
                                        let _ = sync_key(&added.id).await;
                                    }
                                    Ok("已添加到 API Key 管理并完成同步".to_string())
                                }
                                Err(e) => Err(e),
                            };
                            if let Ok(mut q) = queue.lock() {
                                q.push(ApiKeyMsg::GatewayAdded(res));
                            }
                            crate::events::repaint();
                        });
                    }
                });
            }
        });
        ui.add_space(8.0);
    }

    ui.horizontal(|ui| {
        ui.label("Key 名称:");
        ui.add(egui::TextEdit::singleline(&mut st.label).desired_width(200.0));
        if ui
            .add_enabled_ui(!st.creating && !st.label.trim().is_empty(), |ui| {
                ant_button(
                    ui,
                    p,
                    if st.creating { "生成中…" } else { "生成 API Key" },
                    BtnKind::Primary,
                    BtnSize::Middle,
                    Some(Icon::Key),
                )
            })
            .inner
            .clicked()
        {
            st.creating = true;
            st.error = None;
            let acc_id = st.account_id.clone();
            let label = st.label.trim().to_string();
            let queue = Arc::clone(&st.queue);
            spawn(async move {
                let res = match get_account_data().accounts.into_iter().find(|a| a.id == acc_id) {
                    Some(acc) => create_account_api_key(&acc, &label).await,
                    None => Err("账号不存在".to_string()),
                };
                if let Ok(mut q) = queue.lock() {
                    q.push(ApiKeyMsg::Created(res));
                }
                crate::events::repaint();
            });
        }
        if ui.button("刷新列表").clicked() {
            st.reload();
        }
    });

    if let Some(err) = &st.error {
        ui.label(RichText::new(err).small().color(p.danger));
    }

    ui.add_space(8.0);
    if st.loading {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("正在加载该账号下已有的 API Key…");
        });
    } else if st.items.is_empty() {
        ui.label(RichText::new("该账号暂无远端 API Key").small().color(p.text_muted));
    } else {
        egui::ScrollArea::vertical()
            .id_salt(Id::NULL.with("acc_api_keys_list"))
            .max_height(220.0)
            .show(ui, |ui| {
                for item in &st.items {
                    section_card(ui, p, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&item.label).strong());
                            ui.label(RichText::new(&item.key_prefix).small().monospace().color(p.text_muted));
                            ui.label(
                                RichText::new(format_full_datetime(Some(item.created_at)))
                                    .small()
                                    .color(p.text_muted),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .small_button(RichText::new("删除").color(p.danger))
                                    .clicked()
                                {
                                    let acc_id = st.account_id.clone();
                                    let kid = item.key_id.clone();
                                    let queue = Arc::clone(&st.queue);
                                    spawn(async move {
                                        let res = match get_account_data()
                                            .accounts
                                            .into_iter()
                                            .find(|a| a.id == acc_id)
                                        {
                                            Some(acc) => {
                                                delete_account_api_key(&acc, &kid).await.map(|r| r.key_id)
                                            }
                                            None => Err("账号不存在".to_string()),
                                        };
                                        if let Ok(mut q) = queue.lock() {
                                            q.push(ApiKeyMsg::Deleted(res));
                                        }
                                        crate::events::repaint();
                                    });
                                }
                            });
                        });
                    });
                    ui.add_space(4.0);
                }
            });
    }
}

fn render_batch_create_api_key_modal(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    st: &mut BatchCreateApiKeyState,
) {
    modal_alert(
        ui,
        p,
        TagColor::Processing,
        &tr(
            "accountIo.batchApiKeyAlert",
            "按列表顺序逐个为账号生成一个 API Key，单个失败不影响后续账号。完整 Key 只显示这一次，生成后请复制或添加到 API Key 管理。",
        ),
        None,
    );
    ui.add_space(6.0);

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
        ui.label(tr("common.name", "Key 名称"));
        ui.add_enabled(
            !st.running,
            egui::TextEdit::singleline(&mut st.label)
                .desired_width(180.0)
                .hint_text(tr("accountIo.apiKeyNamePlaceholder", "密钥名称（留空则每个随机生成）")),
        );
        let _ = batch_concurrency_stepper(ui, p, st.running);
        if st.running {
            ui.spinner();
            if ant_button(
                ui,
                p,
                &tr("accountIo.abort", "中止"),
                BtnKind::Danger,
                BtnSize::Middle,
                None,
            )
            .clicked()
            {
                st.cancel.store(true, Ordering::Relaxed);
            }
        } else {
            let has_fail = st.started && st.rows.iter().any(|r| r.state == BatchItemState::Fail);
            let btn_lbl = if has_fail {
                "重试失败项".to_string()
            } else {
                "开始生成".to_string()
            };
            if ui
                .add_enabled_ui(!st.label.trim().is_empty(), |ui| {
                    ant_button(ui, p, &btn_lbl, BtnKind::Primary, BtnSize::Middle, Some(Icon::Key))
                })
                .inner
                .clicked()
            {
                st.start(has_fail);
            }
        }
    });

    if st.confirm_close {
        ui.add_space(6.0);
        section_card(ui, p, |ui| {
            ui.label(
                RichText::new("生成的 API Key 明文仅在本次展示一次！尚未复制或导入到网关，确定要直接关闭吗？")
                    .small()
                    .color(p.warning),
            );
            ui.horizontal(|ui| {
                if ui.small_button("一键复制全部 Key").clicked() {
                    let txt: Vec<String> = st
                        .rows
                        .iter()
                        .filter(|r| r.state == BatchItemState::Ok)
                        .map(|r| r.api_key.clone())
                        .collect();
                    let _ = copy_to_clipboard(&txt.join("\n"));
                    st.saved_or_copied = true;
                    st.confirm_close = false;
                    toast("success", tr_fmt("accountIo.apiKeysCopied", "已复制 {count} 个 API Key", &[("count", &txt.len().to_string())]));
                }
                if ui.small_button(tr("accountIo.closeAnyway", "仍然关闭")).clicked() {
                    st.saved_or_copied = true;
                    st.confirm_close = false;
                }
            });
        });
    }

    if !st.rows.is_empty() {
        let ok_cnt = st.rows.iter().filter(|r| r.state == BatchItemState::Ok).count();
        let err_cnt = st.rows.iter().filter(|r| r.state == BatchItemState::Fail).count();
        let pending_cnt = st
            .rows
            .iter()
            .filter(|r| matches!(r.state, BatchItemState::Pending | BatchItemState::Running))
            .count();
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            let _ = ant_tag(ui, p, &format!("进度 {}/{}", st.done, st.rows.len()), TagColor::Processing);
            let _ = ant_tag(ui, p, &format!("{} {ok_cnt}", tr("common.success", "成功")), TagColor::Success);
            if err_cnt > 0 {
                let _ = ant_tag(ui, p, &format!("{} {err_cnt}", tr("common.failed", "失败")), TagColor::Error);
            }
            if pending_cnt > 0 {
                let _ = ant_tag(ui, p, &format!("待处理 {pending_cnt}"), TagColor::Default);
            }
            if ok_cnt > 0 && ui.small_button("复制全部 Key").clicked() {
                let txt: Vec<String> = st
                    .rows
                    .iter()
                    .filter(|r| r.state == BatchItemState::Ok)
                    .map(|r| r.api_key.clone())
                    .collect();
                let _ = copy_to_clipboard(&txt.join("\n"));
                st.saved_or_copied = true;
                toast(
                    "success",
                    tr_fmt(
                        "accountIo.apiKeysCopied",
                        "已复制 {count} 个 API Key",
                        &[("count", &ok_cnt.to_string())],
                    ),
                );
            }
        });

        if ok_cnt > 0 && !st.running {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                region_selector(ui, "batch_ak_gw_reg", &mut st.gw_region);
                if ui
                    .add_enabled(
                        !st.gw_busy,
                        egui::Button::new(tr("accountIo.addToApiKeys", "添加到 API Key 管理")),
                    )
                    .clicked()
                {
                    st.gw_busy = true;
                    let lines: String = st
                        .rows
                        .iter()
                        .filter(|r| r.state == BatchItemState::Ok)
                        .map(|r| r.api_key.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    let reg = st.gw_region.clone();
                    let queue = Arc::clone(&st.queue);
                    spawn(async move {
                        let res = match import_keys(&lines, Some(&reg)) {
                            Ok(imp) => {
                                let ids: Vec<String> = imp
                                    .data
                                    .keys
                                    .iter()
                                    .filter(|k| lines.contains(&k.key))
                                    .map(|k| k.id.clone())
                                    .collect();
                                if !ids.is_empty() {
                                    let _ = sync_keys_batch(ids, "batch_create").await;
                                }
                                Ok(format!("已导入 {} 个 API Key（跳过 {}）", imp.added, imp.skipped))
                            }
                            Err(e) => Err(e),
                        };
                        if let Ok(mut q) = queue.lock() {
                            q.push(BatchKeyMsg::ImportedGateway(res));
                        }
                        crate::events::repaint();
                    });
                }
            });
        }

        ui.add_space(6.0);
        egui::ScrollArea::vertical()
            .id_salt(Id::NULL.with("batch_ak_rows"))
            .max_height(240.0)
            .show(ui, |ui| {
                for r in &st.rows {
                    section_card(ui, p, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&r.email).strong());
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                match r.state {
                                    BatchItemState::Pending => {
                                        ui.label(
                                            RichText::new(tr("accountIo.rowPending", "等待生成"))
                                                .small()
                                                .color(p.text_muted),
                                        );
                                    }
                                    BatchItemState::Running => {
                                        ui.label(
                                            RichText::new(tr("accountIo.rowRunning", "生成中"))
                                                .small()
                                                .color(p.primary),
                                        );
                                        ui.spinner();
                                    }
                                    BatchItemState::Ok => {
                                        if ant_button(
                                            ui,
                                            p,
                                            &tr("common.copy", "复制"),
                                            BtnKind::Link,
                                            BtnSize::Small,
                                            Some(Icon::Copy),
                                        )
                                        .clicked()
                                        {
                                            let _ = copy_to_clipboard(&r.api_key);
                                            st.saved_or_copied = true;
                                            toast("success", tr("accountIo.apiKeyCopied", "已复制 API Key"));
                                        }
                                        ui.label(RichText::new(mask_key(&r.api_key)).small().monospace());
                                        let _ = ant_tag(
                                            ui,
                                            p,
                                            &tr("accountIo.rowDone", "已生成"),
                                            TagColor::Success,
                                        );
                                    }
                                    BatchItemState::Fail => {
                                        if let Some(err) = &r.error {
                                            ui.label(RichText::new(err).small().color(p.danger));
                                        }
                                        let _ = ant_tag(
                                            ui,
                                            p,
                                            &tr("common.failed", "失败"),
                                            TagColor::Error,
                                        );
                                    }
                                }
                            });
                        });
                    });
                    ui.add_space(4.0);
                }
            });
    }
}

fn render_subscription_modal(ui: &mut egui::Ui, p: &ThemePalette, st: &mut SubscriptionState) {
    if st.loading {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("正在检查最新订阅状态与可用方案…");
        });
        return;
    }
    if let Some(err) = &st.error {
        ui.label(RichText::new(err).color(p.danger));
        if ui.button("重试").clicked() {
            st.load();
        }
        return;
    }
    if let Some(url) = &st.checkout_url {
        section_card(ui, p, |ui| {
            ui.label(RichText::new("结账链接已生成").strong().color(p.success));
            ui.horizontal(|ui| {
                ui.label(RichText::new(url).small().monospace());
                if ui.small_button("复制链接").clicked() {
                    let _ = copy_to_clipboard(url);
                    toast("success", "已复制结账链接");
                }
                if ui.small_button("打开浏览器").clicked() {
                    let u = url.clone();
                    spawn(async move {
                        let _ = open_url(&u, None).await;
                    });
                }
            });
        });
        ui.add_space(8.0);
    }

    if let Some(entry) = st.entry.clone() {
        for plan in &entry.plans {
            let (_, sub_col) = subscription_badge(&plan.subscription_type, Some(&plan.title));
            section_card(ui, p, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&plan.title).size(15.0).strong().color(sub_col));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let price = format!(
                            "{} {:.2} / {}",
                            plan.currency, plan.amount, plan.billing_interval
                        );
                        ui.label(RichText::new(price).strong().color(p.text_primary));
                    });
                });
                if !plan.feature_header.is_empty() {
                    ui.label(RichText::new(&plan.feature_header).small().color(p.text_muted));
                }
                for feat in &plan.features {
                    ui.label(RichText::new(format!("• {feat}")).small());
                }
                ui.add_space(4.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled_ui(!st.creating, |ui| {
                            ant_button(ui, p, "订阅此方案", BtnKind::Primary, BtnSize::Middle, None)
                        })
                        .inner
                        .clicked()
                    {
                        st.creating = true;
                        st.error = None;
                        let acc_id = st.account_id.clone();
                        let sub_type = plan.subscription_type.clone();
                        let queue = Arc::clone(&st.queue);
                        spawn(async move {
                            let res = match get_account_data()
                                .accounts
                                .into_iter()
                                .find(|a| a.id == acc_id)
                            {
                                Some(acc) => create_subscription_checkout(&acc, &sub_type, false)
                                    .await
                                    .map(|c| c.url),
                                None => Err("账号不存在".to_string()),
                            };
                            if let Ok(mut q) = queue.lock() {
                                q.push(SubMsg::CheckoutCreated(res));
                            }
                            crate::events::repaint();
                        });
                    }
                });
            });
            ui.add_space(6.0);
        }
        if !entry.disclaimer.is_empty() {
            for d in &entry.disclaimer {
                ui.label(RichText::new(d).small().color(p.text_muted));
            }
        }
    }
}

fn render_batch_subscription_modal(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    st: &mut BatchSubscriptionState,
) {
    if st.loading_plans {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(tr(
                "accountForms.batchSubLoadingPlans",
                "正在用第一个账号查询可开通的订阅档位…",
            ));
        });
        return;
    }
    if let Some(err) = &st.error {
        modal_alert(
            ui,
            p,
            TagColor::Error,
            &tr("accountForms.batchSubPlansQueryFailed", "订阅档位查询失败"),
            Some(err),
        );
        ui.add_space(6.0);
        if ant_button(ui, p, &tr("common.retry", "重试"), BtnKind::Primary, BtnSize::Middle, Some(Icon::Refresh)).clicked() {
            st.load_plans();
        }
        return;
    }

    modal_alert(
        ui,
        p,
        TagColor::Processing,
        &tr(
            "accountForms.batchSubAlert",
            "为每个账号生成所选档位的 Stripe 订阅链接，单个失败不影响后续账号；已有订阅的账号会判为失败，已自动排除 Stripe 账单管理链接。",
        ),
        None,
    );
    ui.add_space(8.0);

    // 按档位分组标签页（切换档位时还原该档位缓存的链接与错误）
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
        ui.label(strong(tr("accountForms.batchSubPlanType", "订阅类型"), 12.5));
        let mut switch_plan: Option<String> = None;
        for pl in &st.plans {
            let price = if pl.currency == "USD" {
                format!("${:.0}", pl.amount)
            } else {
                format!("{:.0} {}", pl.amount, pl.currency)
            };
            let tier_ok = st
                .results_by_plan
                .get(&pl.subscription_type)
                .map(|m| m.values().filter(|v| v.url.is_some()).count())
                .unwrap_or(0);
            let lbl = if tier_ok > 0 {
                format!("{} · {price}/{} ({tier_ok})", pl.title, pl.billing_interval)
            } else {
                format!("{} · {price}/{}", pl.title, pl.billing_interval)
            };
            let is_sel = st.selected_plan_type == pl.subscription_type;
            if ui
                .add_enabled_ui(!st.running, |ui| chip_toggle(ui, p, &lbl, is_sel))
                .inner
                .clicked()
                && !is_sel
            {
                switch_plan = Some(pl.subscription_type.clone());
            }
        }
        if let Some(next_plan) = switch_plan {
            st.selected_plan_type = next_plan;
            st.apply_plan_results();
        }
    });

    let ok_cnt = st.checkout_rows().len();
    let fail_cnt = st
        .rows
        .iter()
        .filter(|r| r.state == BatchItemState::Fail)
        .count();
    let pending_cnt = st
        .rows
        .iter()
        .filter(|r| matches!(r.state, BatchItemState::Pending | BatchItemState::Running))
        .count();

    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
        let _ = ant_tag(
            ui,
            p,
            &tr_fmt(
                "accountForms.batchSubTotal",
                "共 {count} 个账号",
                &[("count", &st.rows.len().to_string())],
            ),
            TagColor::Processing,
        );
        let _ = ant_tag(
            ui,
            p,
            &format!("{} {ok_cnt}", tr("common.success", "成功")),
            TagColor::Success,
        );
        if fail_cnt > 0 {
            let _ = ant_tag(
                ui,
                p,
                &format!("{} {fail_cnt}", tr("common.failed", "失败")),
                TagColor::Error,
            );
        }
        let _ = ant_tag(
            ui,
            p,
            &tr_fmt(
                "accountForms.batchSubStatPending",
                "未生成 {count}",
                &[("count", &pending_cnt.to_string())],
            ),
            TagColor::Default,
        );
        if st.running {
            ui.spinner();
            ui.label(
                RichText::new(tr_fmt(
                    "accountForms.batchSubProgress",
                    "正在生成 {current}/{total}",
                    &[
                        ("current", &(st.done + 1).min(st.rows.len()).to_string()),
                        ("total", &st.rows.len().to_string()),
                    ],
                ))
                .small()
                .color(p.primary),
            );
        }
    });

    ui.add_space(8.0);
    let mask_email = {
        let s = get_settings();
        s.privacy_mode && s.account_privacy_fields.iter().any(|f| f == "email")
    };
    egui::ScrollArea::vertical()
        .id_salt(Id::NULL.with("batch_sub_rows"))
        .max_height(240.0)
        .show(ui, |ui| {
            for r in &st.rows {
                section_card(ui, p, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(strong(display_email(&r.email, mask_email), 12.5));
                        if let Some(sub) = &r.subscription {
                            let (sub_lbl, _) = subscription_badge(sub, None);
                            let _ = ant_tag(ui, p, &sub_lbl, TagColor::Default);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| match r.state {
                            BatchItemState::Pending => {
                                ui.label(
                                    RichText::new(tr("accountForms.batchSubPending", "等待生成"))
                                        .small()
                                        .color(p.text_muted),
                                );
                            }
                            BatchItemState::Running => {
                                ui.label(
                                    RichText::new(tr("accountForms.batchSubRunning", "生成中"))
                                        .small()
                                        .color(p.primary),
                                );
                                ui.spinner();
                            }
                            BatchItemState::Ok => {
                                if ant_button(
                                    ui,
                                    p,
                                    "打开",
                                    BtnKind::Link,
                                    BtnSize::Small,
                                    None,
                                )
                                .clicked()
                                {
                                    let u = r.url.clone();
                                    spawn(async move {
                                        let _ = open_url(&u, None).await;
                                    });
                                }
                                if ant_button(
                                    ui,
                                    p,
                                    &tr("accountForms.batchSubCopyLink", "复制链接"),
                                    BtnKind::Link,
                                    BtnSize::Small,
                                    None,
                                )
                                .clicked()
                                {
                                    let _ = copy_to_clipboard(&r.url);
                                    toast(
                                        "success",
                                        tr("accountForms.batchSubLinkCopied", "已复制订阅链接"),
                                    );
                                }
                                let _ = ant_tag(
                                    ui,
                                    p,
                                    &tr("accountForms.batchSubDone", "已生成"),
                                    TagColor::Success,
                                );
                            }
                            BatchItemState::Fail => {
                                if let Some(err) = &r.error {
                                    ui.label(RichText::new(err).small().color(p.danger))
                                        .on_hover_text(err);
                                }
                                let _ = ant_tag(
                                    ui,
                                    p,
                                    &tr("common.failed", "失败"),
                                    TagColor::Error,
                                );
                            }
                        });
                    });
                });
                ui.add_space(4.0);
            }
        });

    // 复制字段选择器（对齐上游：邮箱 / 订阅链接，---- 分隔）
    if st.copy_picker_open {
        ui.add_space(6.0);
        section_card(ui, p, |ui| {
            ui.label(strong(
                tr_fmt(
                    "accountForms.batchSubCopyPickerTitle",
                    "复制到剪贴板（{count}个账号）",
                    &[("count", &ok_cnt.to_string())],
                ),
                12.5,
            ));
            ui.label(
                RichText::new(tr_fmt(
                    "accountForms.batchSubCopyTip",
                    "选择要复制的字段，按 {fields} 的顺序排列。",
                    &[("fields", "邮箱 → 订阅链接")],
                ))
                .small()
                .color(p.text_muted),
            );
            ui.horizontal(|ui| {
                ant_checkbox(ui, p, &mut st.copy_email, &tr("common.email", "邮箱"));
                ant_checkbox(
                    ui,
                    p,
                    &mut st.copy_url,
                    &tr("accountForms.subscriptionLink", "订阅链接"),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let can_copy = ok_cnt > 0 && (st.copy_email || st.copy_url);
                    if ui
                        .add_enabled_ui(can_copy, |ui| {
                            ant_button(ui, p, &tr("common.copy", "复制"), BtnKind::Primary, BtnSize::Small, Some(Icon::Copy))
                        })
                        .inner
                        .clicked()
                    {
                        let txt: String = st
                            .checkout_rows()
                            .iter()
                            .map(|r| {
                                let mut parts = Vec::new();
                                if st.copy_email {
                                    parts.push(r.email.as_str());
                                }
                                if st.copy_url {
                                    parts.push(r.url.as_str());
                                }
                                parts.join("----")
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        let _ = copy_to_clipboard(&txt);
                        toast(
                            "success",
                            tr_fmt(
                                "accountForms.batchSubCopied",
                                "已复制 {count} 个订阅链接到剪贴板",
                                &[("count", &ok_cnt.to_string())],
                            ),
                        );
                        st.copy_picker_open = false;
                    }
                    if ant_button(ui, p, &tr("common.cancel", "取消"), BtnKind::Default, BtnSize::Small, None).clicked() {
                        st.copy_picker_open = false;
                    }
                });
            });
        });
    }

    ui.add_space(10.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
        let no_dl = ok_cnt == 0 || st.running;
        if ui
            .add_enabled_ui(!no_dl, |ui| {
                ant_button(
                    ui,
                    p,
                    &tr_fmt(
                        "accountForms.batchSubDownloadTxt",
                        "下载 txt（{count}）",
                        &[("count", &ok_cnt.to_string())],
                    ),
                    BtnKind::Default,
                    BtnSize::Small,
                    Some(Icon::Download),
                )
            })
            .inner
            .clicked()
        {
            let txt: String = st
                .checkout_rows()
                .iter()
                .map(|r| format!("{}----{}", r.email, r.url))
                .collect::<Vec<_>>()
                .join("\n");
            let plan = st
                .selected_plan_title()
                .replace(|c: char| !c.is_ascii_alphanumeric() && c != '+', "_");
            let name = format!("subscription-{plan}-{ok_cnt}-{}.txt", export_stamp());
            crate::runtime::spawn(async move {
                match export_to_file(&format!("{txt}\n"), &name).await {
                    Ok(v) if v.get("saved").and_then(|s| s.as_bool()) == Some(true) => {
                        toast(
                            "success",
                            tr_fmt(
                                "accountForms.batchSubExported",
                                "已导出 {count} 个订阅链接",
                                &[("count", &ok_cnt.to_string())],
                            ),
                        );
                    }
                    Ok(_) => {}
                    Err(e) => toast("error", format!("导出失败: {e}")),
                }
            });
        }
        if ui
            .add_enabled_ui(!no_dl, |ui| {
                ant_button(
                    ui,
                    p,
                    &tr_fmt(
                        "accountForms.batchSubDownloadXlsx",
                        "下载 xlsx（{count}）",
                        &[("count", &ok_cnt.to_string())],
                    ),
                    BtnKind::Default,
                    BtnSize::Small,
                    Some(Icon::Download),
                )
            })
            .inner
            .clicked()
        {
            let rows_data: Vec<Vec<Value>> = st
                .checkout_rows()
                .iter()
                .map(|r| vec![Value::String(r.email.clone()), Value::String(r.url.clone())])
                .collect();
            let sheet = XlsxSheet {
                name: tr("accountForms.subscriptionLink", "订阅链接"),
                columns: vec![
                    XlsxColumn { title: tr("common.email", "邮箱"), width: Some(36.0), format: None, decimals: None },
                    XlsxColumn { title: tr("accountForms.subscriptionLink", "订阅链接"), width: Some(120.0), format: Some("link".into()), decimals: None },
                ],
                rows: rows_data,
            };
            let plan = st
                .selected_plan_title()
                .replace(|c: char| !c.is_ascii_alphanumeric() && c != '+', "_");
            let name = format!("subscription-{plan}-{ok_cnt}-{}.xlsx", export_stamp());
            crate::runtime::spawn(async move {
                match export_to_xlsx(&sheet, &name).await {
                    Ok(v) if v.get("saved").and_then(|s| s.as_bool()) == Some(true) => {
                        toast(
                            "success",
                            tr_fmt(
                                "accountForms.batchSubExported",
                                "已导出 {count} 个订阅链接",
                                &[("count", &ok_cnt.to_string())],
                            ),
                        );
                    }
                    Ok(_) => {}
                    Err(e) => toast("error", format!("导出失败: {e}")),
                }
            });
        }
        if ui
            .add_enabled_ui(!no_dl, |ui| {
                ant_button(
                    ui,
                    p,
                    &tr_fmt(
                        "accountForms.batchSubCopyToClipboard",
                        "复制到剪贴板（{count}）",
                        &[("count", &ok_cnt.to_string())],
                    ),
                    BtnKind::Default,
                    BtnSize::Small,
                    Some(Icon::Copy),
                )
            })
            .inner
            .clicked()
        {
            st.copy_picker_open = !st.copy_picker_open;
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if st.running {
                let lbl = if st.aborted {
                    tr("accountForms.batchSubAborting", "正在中止")
                } else {
                    tr("accountForms.batchSubAbort", "中止")
                };
                if ant_button(ui, p, &lbl, BtnKind::Danger, BtnSize::Middle, None).clicked() {
                    st.aborted = true;
                    st.cancel.store(true, Ordering::Relaxed);
                }
            } else {
                let retry_fail = st.started && fail_cnt > 0;
                let btn_lbl = if retry_fail {
                    tr("accountForms.batchSubRetryFailed", "重试失败项")
                } else {
                    tr("accountForms.batchSubStart", "开始生成")
                };
                let can_start = !st.selected_plan_type.is_empty() && (pending_cnt > 0 || fail_cnt > 0);
                if ui
                    .add_enabled_ui(can_start, |ui| {
                        ant_button(ui, p, &btn_lbl, BtnKind::Primary, BtnSize::Middle, None)
                    })
                    .inner
                    .clicked()
                {
                    st.start(retry_fail);
                }
            }
            let _ = batch_concurrency_stepper(ui, p, st.running);
        });
    });
}

fn render_usage_history_modal(ui: &mut egui::Ui, p: &ThemePalette, st: &mut UsageHistoryState) {
    let precision = get_settings().usage_precision;
    let total_delta: f64 = st.entries.iter().map(|e| e.delta.max(0.0)).sum();
    let latest = st.entries.last().cloned();
    let mut want_refresh = false;

    ui.horizontal_wrapped(|ui| {
        let _ = ant_tag(ui, p, &format!("记录 {} 条", st.entries.len()), TagColor::Processing);
        if let Some(ref l) = latest {
            let c = if l.percent_used >= 0.9 {
                TagColor::Error
            } else if l.percent_used >= 0.7 {
                TagColor::Warning
            } else {
                TagColor::Success
            };
            let _ = ant_tag(
                ui,
                p,
                &format!("最新 {}", format_credits_pair(Some(l.current), Some(l.limit), precision, true)),
                c,
            );
        }
        let _ = ant_tag(
            ui,
            p,
            &format!("累计增量 {}", format_credits(Some(total_delta), precision)),
            TagColor::Purple,
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add_enabled(
                    !st.refreshing,
                    egui::Button::new(if st.refreshing { "刷新中…" } else { "刷新并记录" }),
                )
                .clicked()
            {
                want_refresh = true;
            }
            if !st.entries.is_empty() && ui.button("导出 XLSX").clicked() {
                let sheet = XlsxSheet {
                    name: "用量历史".to_string(),
                    columns: vec![
                        XlsxColumn { title: "时间".into(), width: Some(22.0), format: None, decimals: None },
                        XlsxColumn { title: "已用额度".into(), width: Some(14.0), format: Some("number".into()), decimals: Some(2) },
                        XlsxColumn { title: "总额度".into(), width: Some(14.0), format: Some("number".into()), decimals: Some(2) },
                        XlsxColumn { title: "增量".into(), width: Some(12.0), format: Some("number".into()), decimals: Some(2) },
                        XlsxColumn { title: "使用率%".into(), width: Some(12.0), format: Some("number".into()), decimals: Some(2) },
                    ],
                    rows: st
                        .entries
                        .iter()
                        .rev()
                        .map(|e| {
                            vec![
                                Value::String(format_full_datetime(Some(e.at))),
                                json!(e.current),
                                json!(e.limit),
                                json!(e.delta),
                                json!(e.percent_used * 100.0),
                            ]
                        })
                        .collect(),
                };
                let fname = format!("usage-history-{}.xlsx", export_stamp());
                crate::runtime::spawn(async move {
                    match export_to_xlsx(&sheet, &fname).await {
                        Ok(v) if v.get("saved").and_then(|s| s.as_bool()) == Some(true) => {
                            toast("success", "用量历史 XLSX 导出成功");
                        }
                        Ok(_) => {}
                        Err(e) => toast("error", format!("导出失败: {e}")),
                    }
                });
            }
            if !st.entries.is_empty() && ui.button(RichText::new("清空").color(p.danger)).clicked() {
                st.confirm_clear = true;
            }
        });
    });
    if want_refresh {
        st.refresh_now();
    }

    if st.confirm_clear {
        ui.add_space(6.0);
        section_card(ui, p, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("确认清空该账号全部用量历史记录？").color(p.danger));
                if ui.small_button("确认清空").clicked() {
                    let removed = clear_usage_history(&st.account_id);
                    st.entries.clear();
                    st.confirm_clear = false;
                    toast("success", format!("已清空 {removed} 条记录"));
                }
                if ui.small_button("取消").clicked() {
                    st.confirm_clear = false;
                }
            });
        });
    }

    ui.add_space(8.0);
    if st.entries.is_empty() {
        ui.label(RichText::new("暂无用量趋势记录，点击“刷新并记录”开始采样。").small().color(p.text_muted));
        return;
    }

    let points: Vec<LinePoint> = st
        .entries
        .iter()
        .map(|e| LinePoint {
            label: format_full_datetime(Some(e.at)),
            value: e.current,
            detail: format!(
                "{} / {} (Δ{:+.2}, {:.1}%)",
                format_credits(Some(e.current), precision),
                format_credits(Some(e.limit), precision),
                e.delta,
                e.percent_used * 100.0
            ),
        })
        .collect();
    line_chart(ui, p, &points, p.primary, 180.0);

    ui.add_space(8.0);
    egui::ScrollArea::vertical()
        .id_salt(Id::NULL.with("usage_hist_table"))
        .max_height(180.0)
        .show(ui, |ui| {
            for e in st.entries.iter().rev() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format_full_datetime(Some(e.at))).small().monospace());
                    ui.label(
                        RichText::new(format_credits_pair(Some(e.current), Some(e.limit), precision, true))
                            .small()
                            .strong(),
                    );
                    let delta_col = if e.delta > 0.0 { p.warning } else { p.text_muted };
                    ui.label(RichText::new(format!("Δ{:+.2}", e.delta)).small().color(delta_col));
                    ui.label(RichText::new(format!("{:.1}%", e.percent_used * 100.0)).small().color(p.text_muted));
                });
            }
        });
}

fn render_batch_models_modal(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    st: &mut BatchModelsState,
    switch_to: &mut Option<AccountModalRequest>,
) {
    let mut ok_count = 0usize;
    let mut fail_cnt = 0usize;
    let mut count_buckets: HashMap<usize, usize> = HashMap::new();
    for r in &st.rows {
        match r.state {
            BatchItemState::Ok => {
                ok_count += 1;
                *count_buckets.entry(r.models.len()).or_insert(0) += 1;
            }
            BatchItemState::Fail => fail_cnt += 1,
            _ => {}
        }
    }
    let mut bucket_keys: Vec<usize> = count_buckets.keys().copied().collect();
    bucket_keys.sort_unstable();

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
        if st.running {
            ui.spinner();
            ui.label(format!("正在查询 {}/{}…", st.done, st.rows.len()));
            if ant_button(
                ui,
                p,
                &tr("common.abort", "中止"),
                BtnKind::Danger,
                BtnSize::Small,
                None,
            )
            .clicked()
            {
                st.cancel.store(true, Ordering::Relaxed);
            }
        } else {
            let _ = ant_tag(
                ui,
                p,
                &format!("完成 {}/{}", st.done, st.rows.len()),
                TagColor::Processing,
            );
            if fail_cnt > 0
                && ant_button(
                    ui,
                    p,
                    "重试失败项",
                    BtnKind::Primary,
                    BtnSize::Small,
                    Some(Icon::Refresh),
                )
                .clicked()
            {
                st.start(true);
            }
            if ant_button(
                ui,
                p,
                "重新查询",
                BtnKind::Default,
                BtnSize::Small,
                Some(Icon::Refresh),
            )
            .clicked()
            {
                st.start(false);
            }
        }
        let _ = batch_concurrency_stepper(ui, p, st.running);
    });

    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        if chip_toggle(
            ui,
            p,
            &format!("{} ({})", tr("common.all", "全部"), st.rows.len()),
            st.filter == BatchModelFilter::All,
        )
        .clicked()
        {
            st.filter = BatchModelFilter::All;
        }
        if chip_toggle(
            ui,
            p,
            &format!("{} ({ok_count})", tr("common.success", "成功")),
            st.filter == BatchModelFilter::Success,
        )
        .clicked()
        {
            st.filter = BatchModelFilter::Success;
        }
        for cnt in bucket_keys {
            let n = count_buckets.get(&cnt).copied().unwrap_or(0);
            if chip_toggle(
                ui,
                p,
                &format!("{cnt} 个模型 ({n})"),
                st.filter == BatchModelFilter::Count(cnt),
            )
            .clicked()
            {
                st.filter = BatchModelFilter::Count(cnt);
            }
        }
        if fail_cnt > 0
            && chip_toggle(
                ui,
                p,
                &format!("{} ({fail_cnt})", tr("common.failed", "失败")),
                st.filter == BatchModelFilter::Failed,
            )
            .clicked()
        {
            st.filter = BatchModelFilter::Failed;
        }
    });

    let visible: Vec<&BatchModelsRow> = st
        .rows
        .iter()
        .filter(|r| match st.filter {
            BatchModelFilter::All => true,
            BatchModelFilter::Success => r.state == BatchItemState::Ok,
            BatchModelFilter::Failed => r.state == BatchItemState::Fail,
            BatchModelFilter::Count(c) => r.state == BatchItemState::Ok && r.models.len() == c,
        })
        .collect();

    if !st.running && !visible.is_empty() {
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            let filtered_ids: Vec<String> = visible.iter().map(|r| r.account_id.clone()).collect();
            if ui.small_button(format!("导出筛选账号 ({})", filtered_ids.len())).clicked() {
                *switch_to = Some(AccountModalRequest::Export(filtered_ids));
            }
            if ui.small_button("导出模型 TXT").clicked() {
                let txt: String = visible
                    .iter()
                    .filter(|r| matches!(r.state, BatchItemState::Ok | BatchItemState::Fail))
                    .map(|r| {
                        if r.state == BatchItemState::Ok {
                            format!("{}----{}个----{}", r.email, r.models.len(), r.models.join(","))
                        } else {
                            format!("{}----失败----{}", r.email, r.error.as_deref().unwrap_or(""))
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let fname = format!("batch-models-{}.txt", export_stamp());
                crate::runtime::spawn(async move {
                    match export_to_file(&txt, &fname).await {
                        Ok(v) if v.get("saved").and_then(|s| s.as_bool()) == Some(true) => {
                            toast("success", "模型列表 TXT 导出成功");
                        }
                        Ok(_) => {}
                        Err(e) => toast("error", format!("导出失败: {e}")),
                    }
                });
            }
            if ui.small_button("导出 XLSX").clicked() {
                let sheet = XlsxSheet {
                    name: "账号可用模型".to_string(),
                    columns: vec![
                        XlsxColumn { title: "邮箱".into(), width: Some(30.0), format: None, decimals: None },
                        XlsxColumn { title: "状态".into(), width: Some(12.0), format: None, decimals: None },
                        XlsxColumn { title: "模型数".into(), width: Some(10.0), format: Some("number".into()), decimals: Some(0) },
                        XlsxColumn { title: "模型列表 / 错误".into(), width: Some(60.0), format: None, decimals: None },
                    ],
                    rows: visible
                        .iter()
                        .map(|r| {
                            let st_lbl = match r.state {
                                BatchItemState::Ok => "成功",
                                BatchItemState::Fail => "失败",
                                BatchItemState::Running => "查询中",
                                BatchItemState::Pending => "等待中",
                            };
                            vec![
                                Value::String(r.email.clone()),
                                Value::String(st_lbl.into()),
                                json!(r.models.len()),
                                Value::String(if r.state == BatchItemState::Ok {
                                    r.models.join(", ")
                                } else {
                                    r.error.clone().unwrap_or_default()
                                }),
                            ]
                        })
                        .collect(),
                };
                let fname = format!("batch-models-{}.xlsx", export_stamp());
                crate::runtime::spawn(async move {
                    match export_to_xlsx(&sheet, &fname).await {
                        Ok(v) if v.get("saved").and_then(|s| s.as_bool()) == Some(true) => {
                            toast("success", "模型列表 XLSX 导出成功");
                        }
                        Ok(_) => {}
                        Err(e) => toast("error", format!("导出失败: {e}")),
                    }
                });
            }
        });
    }

    ui.add_space(6.0);
    egui::ScrollArea::vertical()
        .id_salt(Id::NULL.with("batch_models_list"))
        .max_height(260.0)
        .show(ui, |ui| {
            for r in visible {
                section_card(ui, p, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(&r.email).strong());
                        match r.state {
                            BatchItemState::Pending => {
                                let _ = ant_tag(ui, p, "等待中", TagColor::Default);
                            }
                            BatchItemState::Running => {
                                ui.spinner();
                                let _ = ant_tag(ui, p, "查询中", TagColor::Processing);
                            }
                            BatchItemState::Ok => {
                                let _ = ant_tag(ui, p, &format!("{} 个模型", r.models.len()), TagColor::Success);
                            }
                            BatchItemState::Fail => {
                                let _ = ant_tag(ui, p, &tr("common.failed", "失败"), TagColor::Error);
                            }
                        }
                    });
                    if r.state == BatchItemState::Ok {
                        ui.label(RichText::new(r.models.join(", ")).small().color(p.text_muted));
                    } else if r.state == BatchItemState::Fail {
                        if let Some(err) = &r.error {
                            ui.label(RichText::new(err).small().color(p.danger));
                        }
                    }
                });
                ui.add_space(4.0);
            }
        });
}

fn render_batch_note_modal(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    account_ids: &[String],
    note: &mut String,
) -> bool {
    ui.label(RichText::new(format!("为选中的 {} 个账号统一设置备注", account_ids.len())).strong());
    ui.add_space(6.0);
    egui::ScrollArea::vertical()
        .id_salt(Id::NULL.with("acc_batch_note_scroll"))
        .max_height(120.0)
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(note)
                    .desired_rows(3)
                    .desired_width(f32::INFINITY)
                    .hint_text("输入新的备注内容（留空点击“清空备注”可清除）"),
            );
        });
    ui.add_space(10.0);
    let mut done = false;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if ant_button(ui, p, "应用备注", BtnKind::Primary, BtnSize::Middle, None).clicked() {
            apply_batch_note(account_ids, (!note.trim().is_empty()).then(|| note.trim().to_string()));
            done = true;
        }
        if ant_button(ui, p, "清空备注", BtnKind::Default, BtnSize::Middle, None).clicked() {
            apply_batch_note(account_ids, None);
            done = true;
        }
    });
    done
}

fn apply_batch_note(account_ids: &[String], note: Option<String>) {
    let set: HashSet<&str> = account_ids.iter().map(String::as_str).collect();
    let mut store = get_account_data();
    let mut cnt = 0usize;
    for acc in &mut store.accounts {
        if set.contains(acc.id.as_str()) {
            acc.note = note.clone();
            cnt += 1;
        }
    }
    set_account_data(store);
    toast(
        "success",
        if note.is_some() {
            format!("已更新 {cnt} 个账号的备注")
        } else {
            format!("已清空 {cnt} 个账号的备注")
        },
    );
}

fn render_batch_query_modal(ui: &mut egui::Ui, p: &ThemePalette, text: &mut String) -> bool {
    ui.label("每行输入一个查询关键词（匹配邮箱 / 昵称 / 备注）：");
    ui.add_space(4.0);
    egui::ScrollArea::vertical()
        .id_salt(Id::NULL.with("acc_batch_query_scroll"))
        .max_height(200.0)
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(text)
                    .desired_rows(8)
                    .desired_width(f32::INFINITY)
                    .hint_text("user1@example.com\nuser2@example.com"),
            );
        });
    let lines: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    ui.add_space(6.0);
    ui.label(RichText::new(format!("共 {} 条有效查询", lines.len())).small().color(p.text_muted));
    ui.add_space(8.0);
    let mut done = false;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if ant_button(ui, p, "应用筛选", BtnKind::Primary, BtnSize::Middle, None).clicked() {
            set_pending_batch_query(lines);
            done = true;
        }
        if ant_button(ui, p, "清空条件", BtnKind::Default, BtnSize::Middle, None).clicked() {
            set_pending_batch_query(Vec::new());
            done = true;
        }
    });
    done
}

fn render_group_manage_modal(ui: &mut egui::Ui, p: &ThemePalette, st: &mut GroupManageState) {
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut st.new_name)
                .desired_width(240.0)
                .hint_text("新分组名称…"),
        );
        if ui
            .add_enabled_ui(!st.new_name.trim().is_empty(), |ui| {
                ant_button(ui, p, "新建分组", BtnKind::Primary, BtnSize::Middle, Some(Icon::Plus))
            })
            .inner
            .clicked()
        {
            let mut store = get_account_data();
            let groups = store.groups.get_or_insert_with(Vec::new);
            let next_order = groups.iter().map(|g| g.order).max().unwrap_or(0) + 1;
            groups.push(AccountGroup {
                id: Uuid::new_v4().to_string(),
                name: st.new_name.trim().to_string(),
                order: next_order,
            });
            set_account_data(store);
            st.new_name.clear();
            toast("success", "已创建分组");
        }
    });

    ui.add_space(8.0);
    let store = get_account_data_arc();
    let groups = store.groups.as_deref().unwrap_or(&[]).to_vec();
    if groups.is_empty() {
        ui.label(RichText::new("暂无分组，请在上方添加。").small().color(p.text_muted));
        return;
    }

    if !st.selected_ids.is_empty() {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("已选 {} 个分组", st.selected_ids.len())).small());
            if ui.small_button(RichText::new("批量删除").color(p.danger)).clicked() {
                let del: Vec<String> = st.selected_ids.drain().collect();
                delete_groups(&del);
            }
        });
        ui.add_space(4.0);
    }

    let len = groups.len();
    egui::ScrollArea::vertical()
        .id_salt(Id::NULL.with("group_manage_list"))
        .max_height(280.0)
        .show(ui, |ui| {
            for (idx, g) in groups.iter().enumerate() {
                let member_count = store
                    .accounts
                    .iter()
                    .filter(|a| !is_account_trashed(a) && group_ids_of_account(a).contains(&g.id))
                    .count();
                section_card(ui, p, |ui| {
                    ui.horizontal(|ui| {
                        let mut sel = st.selected_ids.contains(&g.id);
                        if ui.checkbox(&mut sel, "").changed() {
                            if sel {
                                st.selected_ids.insert(g.id.clone());
                            } else {
                                st.selected_ids.remove(&g.id);
                            }
                        }
                        if st.renaming_id.as_deref() == Some(&g.id) {
                            ui.add(egui::TextEdit::singleline(&mut st.rename_buf).desired_width(150.0));
                            if ui.small_button("保存").clicked() && !st.rename_buf.trim().is_empty() {
                                let mut s = get_account_data();
                                if let Some(list) = &mut s.groups {
                                    if let Some(target) = list.iter_mut().find(|x| x.id == g.id) {
                                        target.name = st.rename_buf.trim().to_string();
                                    }
                                }
                                set_account_data(s);
                                st.renaming_id = None;
                            }
                            if ui.small_button("取消").clicked() {
                                st.renaming_id = None;
                            }
                        } else {
                            ui.label(strong(&g.name, 13.5));
                            let _ = ant_tag(ui, p, &format!("{member_count} 个账号"), TagColor::Processing);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button(RichText::new("删除").color(p.danger)).clicked() {
                                    delete_groups(std::slice::from_ref(&g.id));
                                }
                                if ui.small_button("重命名").clicked() {
                                    st.renaming_id = Some(g.id.clone());
                                    st.rename_buf = g.name.clone();
                                }
                                if idx + 1 < len && ui.small_button("↓").clicked() {
                                    swap_group_order(idx, idx + 1);
                                }
                                if idx > 0 && ui.small_button("↑").clicked() {
                                    swap_group_order(idx, idx - 1);
                                }
                            });
                        }
                    });
                });
                ui.add_space(4.0);
            }
        });
}

fn delete_groups(ids: &[String]) {
    let set: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let mut store = get_account_data();
    if let Some(list) = &mut store.groups {
        list.retain(|g| !set.contains(g.id.as_str()));
    }
    for acc in &mut store.accounts {
        if let Some(gid) = &acc.group_id {
            if set.contains(gid.as_str()) {
                acc.group_id = None;
            }
        }
        if let Some(gids) = &mut acc.group_ids {
            gids.retain(|id| !set.contains(id.as_str()));
        }
    }
    set_account_data(store);
    toast("success", "已删除分组并解绑账号关联");
}

fn swap_group_order(a: usize, b: usize) {
    let mut store = get_account_data();
    if let Some(list) = &mut store.groups {
        if a < list.len() && b < list.len() {
            list.swap(a, b);
            for (idx, g) in list.iter_mut().enumerate() {
                g.order = idx as i64;
            }
        }
    }
    set_account_data(store);
}

fn render_group_picker_modal(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    st: &mut GroupPickerState,
    switch_to: &mut Option<AccountModalRequest>,
) -> bool {
    let store = get_account_data_arc();
    let groups = store.groups.as_deref().unwrap_or(&[]);

    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("为 {} 个账号设置分组", st.account_ids.len())).strong());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.small_button("管理分组").clicked() {
                *switch_to = Some(AccountModalRequest::GroupManage);
            }
        });
    });
    ui.add_space(6.0);

    if groups.is_empty() {
        ui.label(RichText::new("暂无分组，请先点击“管理分组”创建。").small().color(p.text_muted));
        return false;
    }

    for g in groups {
        let mut on = st.selected_groups.contains(&g.id);
        if ui.checkbox(&mut on, &g.name).changed() {
            if on {
                st.selected_groups.insert(g.id.clone());
            } else {
                st.selected_groups.remove(&g.id);
            }
        }
    }

    ui.add_space(10.0);
    let mut done = false;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if ant_button(ui, p, "应用分组", BtnKind::Primary, BtnSize::Middle, None).clicked() {
            let target_ids: HashSet<&str> = st.account_ids.iter().map(String::as_str).collect();
            let chosen: Vec<String> = st.selected_groups.iter().cloned().collect();
            let mut s = get_account_data();
            for acc in &mut s.accounts {
                if target_ids.contains(acc.id.as_str()) {
                    acc.group_id = chosen.first().cloned();
                    acc.group_ids = (!chosen.is_empty()).then(|| chosen.clone());
                }
            }
            set_account_data(s);
            toast("success", format!("已更新 {} 个账号的分组", st.account_ids.len()));
            done = true;
        }
        if ui.button("清空分组").clicked() {
            let target_ids: HashSet<&str> = st.account_ids.iter().map(String::as_str).collect();
            let mut s = get_account_data();
            for acc in &mut s.accounts {
                if target_ids.contains(acc.id.as_str()) {
                    acc.group_id = None;
                    acc.group_ids = None;
                }
            }
            set_account_data(s);
            toast("success", "已清空所选账号的分组");
            done = true;
        }
    });
    done
}

fn render_model_list_modal(ui: &mut egui::Ui, p: &ThemePalette, st: &mut ModelListState) {
    if st.loading {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("正在拉取可用模型列表…");
        });
        return;
    }
    if let Some(err) = &st.error {
        ui.label(RichText::new(err).color(p.danger));
        if ui.button("重试").clicked() {
            st.load();
        }
        return;
    }

    ui.horizontal(|ui| {
        let _ = ant_tag(ui, p, &format!("共 {} 个模型", st.models.len()), TagColor::Processing);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ant_button(ui, p, "刷新", BtnKind::Default, BtnSize::Small, Some(Icon::Refresh)).clicked() {
                st.load();
            }
        });
    });
    ui.add_space(6.0);

    egui::ScrollArea::vertical()
        .id_salt(Id::NULL.with("acc_model_list_scroll"))
        .max_height(360.0)
        .show(ui, |ui| {
            for m in &st.models {
                section_card(ui, p, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(m.model_name.as_deref().unwrap_or(&m.model_id)).strong());
                        ui.label(RichText::new(&m.model_id).small().monospace().color(p.text_muted));
                        if m.rate.is_some() {
                            let r_col = match m.rate.unwrap_or(1.0) {
                                r if r >= 2.0 => TagColor::Warning,
                                r if r <= 0.5 => TagColor::Success,
                                _ => TagColor::Processing,
                            };
                            let _ = ant_tag(
                                ui,
                                p,
                                &format!("{} {}", format_rate(m.rate), m.rate_unit.as_deref().unwrap_or("")),
                                r_col,
                            );
                        }
                        if m.prompt_caching == Some(true) {
                            let _ = ant_tag(ui, p, "缓存", TagColor::Purple);
                        }
                    });
                    if let Some(desc) = m.description.as_deref().filter(|s| !s.is_empty()) {
                        ui.label(RichText::new(desc).small().color(p.text_muted));
                    }
                    let mut meta = Vec::new();
                    if let Some(inp) = m.max_input_tokens {
                        meta.push(format!("输入 {}", format_tokens(inp)));
                    }
                    if let Some(out) = m.max_output_tokens {
                        meta.push(format!("输出 {}", format_tokens(out)));
                    }
                    if let Some(types) = &m.input_types {
                        meta.push(format!("模态 {}", types.join("/")));
                    }
                    if let Some(eff) = &m.effort {
                        meta.push(format!("思考档位 [{}]", eff.options.join(", ")));
                    }
                    if !meta.is_empty() {
                        ui.label(RichText::new(meta.join(" · ")).small().color(p.text_muted));
                    }
                });
                ui.add_space(4.0);
            }
        });
}

// ============ 共用辅助函数 ============

fn region_selector(ui: &mut egui::Ui, id_salt: &str, region: &mut String) {
    ui.horizontal(|ui| {
        ui.label("区域:");
        let cur_label = REGIONS
            .iter()
            .find(|(code, _)| *code == region.as_str())
            .map(|(_, label)| *label)
            .unwrap_or(region.as_str());
        egui::ComboBox::from_id_salt(Id::NULL.with(id_salt))
            .selected_text(cur_label)
            .width(210.0)
            .show_ui(ui, |ui| {
                for (code, label) in REGIONS {
                    ui.selectable_value(region, (*code).to_string(), *label);
                }
            });
    });
}

fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{}K", n / 1_000)
    } else {
        n.to_string()
    }
}

struct AccountUpsertMeta {
    password: Option<String>,
    nickname: Option<String>,
    region: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    start_url: Option<String>,
    auth_method: Option<String>,
    provider: Option<String>,
    fallback_refresh: String,
}

fn upsert_account_from_snapshot(snap: AccountSnapshot, meta: AccountUpsertMeta) -> (String, bool) {
    let idp = normalize_idp(snap.idp.as_deref().or(meta.provider.as_deref()));
    let mut store: AccountStoreData = get_account_data();
    let now = now_ms();
    let expires_at = now + snap.expires_in.unwrap_or(3600) * 1000;
    let access_token = snap.access_token.clone().unwrap_or_default();
    let refresh_token = snap
        .refresh_token
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or(meta.fallback_refresh);

    let existing_idx = store.accounts.iter().position(|a| {
        !is_account_trashed(a)
            && ((snap.user_id.is_some() && a.user_id == snap.user_id)
                || (!snap.email.is_empty()
                    && a.email.eq_ignore_ascii_case(&snap.email)
                    && a.idp.eq_ignore_ascii_case(&idp))
                || (!refresh_token.is_empty() && a.credentials.refresh_token == refresh_token))
    });

    if let Some(idx) = existing_idx {
        let acc = &mut store.accounts[idx];
        if !snap.email.is_empty() {
            acc.email = snap.email.clone();
        }
        if snap.user_id.is_some() {
            acc.user_id = snap.user_id.clone();
        }
        acc.idp = idp.clone();
        if meta.password.is_some() {
            acc.password = meta.password;
        }
        if meta.nickname.is_some() {
            acc.nickname = meta.nickname;
        }
        if snap.profile_arn.is_some() {
            acc.profile_arn = snap.profile_arn.clone();
        }
        acc.credentials.access_token = access_token;
        acc.credentials.refresh_token = refresh_token;
        acc.credentials.expires_at = expires_at;
        if meta.client_id.is_some() {
            acc.credentials.client_id = meta.client_id;
        }
        if meta.client_secret.is_some() {
            acc.credentials.client_secret = meta.client_secret;
        }
        if meta.region.is_some() {
            acc.credentials.region = meta.region;
        }
        if meta.start_url.is_some() {
            acc.credentials.start_url = meta.start_url;
        }
        if meta.auth_method.is_some() {
            acc.credentials.auth_method = meta.auth_method;
        }
        acc.credentials.provider = Some(idp);
        acc.subscription = snap.subscription;
        acc.usage = snap.usage.clone();
        acc.status = "active".to_string();
        acc.last_error = None;
        acc.last_checked_at = Some(now);
        let id = acc.id.clone();
        let email = acc.email.clone();
        set_account_data(store);
        append_usage_point(&id, &snap.usage);
        (email, true)
    } else {
        let id = Uuid::new_v4().to_string();
        let email = snap.email.clone();
        let new_acc = Account {
            id: id.clone(),
            email: email.clone(),
            password: meta.password,
            nickname: meta.nickname,
            note: None,
            idp: idp.clone(),
            group_id: None,
            group_ids: None,
            trashed_at: None,
            user_id: snap.user_id,
            profile_arn: snap.profile_arn.clone(),
            credentials: AccountCredentials {
                access_token,
                refresh_token,
                client_id: meta.client_id,
                client_secret: meta.client_secret,
                region: meta.region.or_else(|| Some(DEFAULT_REGION.to_string())),
                start_url: meta.start_url,
                expires_at,
                auth_method: meta.auth_method,
                provider: Some(idp),
                profile_arn: snap.profile_arn,
                extra: Default::default(),
            },
            subscription: snap.subscription,
            usage: snap.usage.clone(),
            status: "active".to_string(),
            last_error: None,
            is_active: false,
            is_active_cli: Some(false),
            created_at: now,
            last_used_at: 0,
            last_checked_at: Some(now),
            extra: Default::default(),
        };
        store.accounts.push(new_acc);
        set_account_data(store);
        append_usage_point(&id, &snap.usage);
        (email, false)
    }
}

fn merge_full_backup(accounts: &[Account], groups: &[AccountGroup]) -> usize {
    let mut store = get_account_data();
    let existing_group_ids: HashSet<String> = store
        .groups
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|g| g.id.clone())
        .collect();
    if !groups.is_empty() {
        let list = store.groups.get_or_insert_with(Vec::new);
        for g in groups {
            if !existing_group_ids.contains(&g.id) {
                list.push(g.clone());
            }
        }
    }
    let mut count = 0usize;
    for acc in accounts {
        if let Some(pos) = store.accounts.iter().position(|a| {
            a.id == acc.id
                || (!acc.credentials.refresh_token.is_empty()
                    && a.credentials.refresh_token == acc.credentials.refresh_token)
        }) {
            let was_active = store.accounts[pos].is_active;
            let was_cli = store.accounts[pos].is_active_cli;
            store.accounts[pos] = acc.clone();
            store.accounts[pos].is_active = was_active;
            store.accounts[pos].is_active_cli = was_cli;
        } else {
            let mut inserted = acc.clone();
            inserted.is_active = false;
            inserted.is_active_cli = Some(false);
            store.accounts.push(inserted);
        }
        count += 1;
    }
    set_account_data(store);
    count
}
